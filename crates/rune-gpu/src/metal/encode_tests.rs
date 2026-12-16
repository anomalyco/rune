//! Command encoder copies through wgpu's API into this backend: valid copies move exactly the
//! bytes wgpu describes, and invalid ones panic before any Metal blit is recorded, as wgpu's
//! validation would refuse them.

use wgpu::{BufferUsages as B, Extent3d, Origin3d, TexelCopyBufferLayout, TextureDimension, TextureFormat, TextureUsages as T};

use super::custom_test::gpu;
use super::compute_tests::timed;

fn size(width: u32, height: u32, depth: u32) -> Extent3d { Extent3d { width, height, depth_or_array_layers: depth } }

fn at(x: u32, y: u32, z: u32) -> Origin3d { Origin3d { x, y, z } }

fn layout(offset: u64, bytes_per_row: Option<u32>, rows_per_image: Option<u32>) -> TexelCopyBufferLayout {
    TexelCopyBufferLayout { offset, bytes_per_row, rows_per_image }
}

/// Bytes that are never zero, so a texel left unwritten shows.
fn pattern(len: usize, seed: usize) -> Vec<u8> { (0..len).map(|i| ((i * 7 + seed) % 255 + 1) as u8).collect() }

fn texture(device: &wgpu::Device, format: TextureFormat, dimension: TextureDimension, extent: Extent3d, mips: u32, usage: T) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("copy test"),
        size: extent,
        mip_level_count: mips,
        sample_count: 1,
        dimension,
        format,
        usage,
        view_formats: &[],
    })
}

fn rgba(device: &wgpu::Device, extent: Extent3d, mips: u32) -> wgpu::Texture {
    texture(device, TextureFormat::Rgba8Unorm, TextureDimension::D2, extent, mips, T::COPY_SRC | T::COPY_DST)
}

fn buffer(device: &wgpu::Device, len: u64, usage: B) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor { label: Some("copy test"), size: len, usage, mapped_at_creation: false })
}

/// A `COPY_SRC | COPY_DST` buffer holding `data`.
fn filled(device: &wgpu::Device, queue: &wgpu::Queue, data: &[u8]) -> wgpu::Buffer {
    let buf = buffer(device, data.len() as u64, B::COPY_SRC | B::COPY_DST);
    queue.write_buffer(&buf, 0, data);
    buf
}

/// Every byte of `buf`, after the work submitted so far.
fn read(device: &wgpu::Device, queue: &wgpu::Queue, buf: &wgpu::Buffer) -> Vec<u8> {
    let out = buffer(device, buf.size(), B::COPY_DST | B::MAP_READ);
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_buffer_to_buffer(buf, 0, &out, 0, None);
    queue.submit([enc.finish()]);
    let slice = out.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    slice.get_mapped_range().unwrap().to_vec()
}

fn image(texture: &wgpu::Texture, mip: u32, origin: Origin3d) -> wgpu::TexelCopyTextureInfo<'_> {
    wgpu::TexelCopyTextureInfo { texture, mip_level: mip, origin, aspect: wgpu::TextureAspect::All }
}

#[allow(clippy::too_many_arguments)]
fn upload(device: &wgpu::Device, queue: &wgpu::Queue, src: &wgpu::Buffer, l: TexelCopyBufferLayout, dst: &wgpu::Texture, mip: u32, origin: Origin3d, extent: Extent3d) {
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_buffer_to_texture(wgpu::TexelCopyBufferInfo { buffer: src, layout: l }, image(dst, mip, origin), extent);
    queue.submit([enc.finish()]);
}

/// The region read back into a fresh zeroed buffer of `len` bytes laid out as `l`.
#[allow(clippy::too_many_arguments)]
fn download(device: &wgpu::Device, queue: &wgpu::Queue, src: &wgpu::Texture, mip: u32, origin: Origin3d, extent: Extent3d, l: TexelCopyBufferLayout, len: u64) -> Vec<u8> {
    let dst = buffer(device, len, B::COPY_SRC | B::COPY_DST);
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(image(src, mip, origin), wgpu::TexelCopyBufferInfo { buffer: &dst, layout: l }, extent);
    queue.submit([enc.finish()]);
    read(device, queue, &dst)
}

/// Where texel `(x, y)` of image `z` of a region sits in a buffer laid out as `l`, for 4-byte texels.
fn offset_of(l: TexelCopyBufferLayout, extent: Extent3d, x: u32, y: u32, z: u32) -> usize {
    let row = l.bytes_per_row.unwrap_or(extent.width * 4) as usize;
    let rows = l.rows_per_image.unwrap_or(extent.height) as usize;
    l.offset as usize + z as usize * row * rows + y as usize * row + x as usize * 4
}

/// Checks that every texel of the region moved from `a` laid out as `la` to `b` laid out as
/// `lb`, and that every byte of `b` outside the region is still zero.
#[track_caller]
fn assert_same_texels(a: &[u8], la: TexelCopyBufferLayout, b: &[u8], lb: TexelCopyBufferLayout, extent: Extent3d) {
    let mut written = vec![false; b.len()];
    for z in 0..extent.depth_or_array_layers {
        for y in 0..extent.height {
            for x in 0..extent.width {
                let (i, j) = (offset_of(la, extent, x, y, z), offset_of(lb, extent, x, y, z));
                assert_eq!(&b[j..j + 4], &a[i..i + 4], "texel ({x}, {y}) of image {z}");
                written[j..j + 4].fill(true);
            }
        }
    }
    assert!(b.iter().zip(&written).all(|(&byte, &w)| w || byte == 0), "only the region's texels were written");
}

#[test]
fn keep_buffer_texture_round_trips_layers_mips_and_offsets() {
    let (device, queue) = gpu();
    let tex = rgba(&device, size(8, 4, 3), 2);
    // Two layers of a 4×2 region at (2, 1) of layer 1, from a 4-aligned offset with padded rows and images.
    let extent = size(4, 2, 2);
    let up = layout(132, Some(256), Some(5));
    let data = pattern(2048, 1);
    upload(&device, &queue, &filled(&device, &queue, &data), up, &tex, 0, at(2, 1, 1), extent);
    let down = layout(512, Some(512), Some(3));
    assert_same_texels(&data, up, &download(&device, &queue, &tex, 0, at(2, 1, 1), extent, down, 4096), down, extent);
    // Every layer of mip 1, which is 4×2.
    let extent = size(4, 2, 3);
    let up = layout(0, Some(256), Some(2));
    let data = pattern(256 * 6, 9);
    upload(&device, &queue, &filled(&device, &queue, &data), up, &tex, 1, Origin3d::ZERO, extent);
    let down = layout(4, Some(256), Some(4));
    assert_same_texels(&data, up, &download(&device, &queue, &tex, 1, Origin3d::ZERO, extent, down, 4096), down, extent);
}

#[test]
fn keep_a_3d_texture_round_trips_depth_slices() {
    let (device, queue) = gpu();
    let tex = texture(&device, TextureFormat::Rgba8Unorm, TextureDimension::D3, size(8, 4, 4), 1, T::COPY_SRC | T::COPY_DST);
    let extent = size(8, 4, 2);
    let up = layout(0, Some(256), Some(6));
    let data = pattern(256 * 10, 3);
    upload(&device, &queue, &filled(&device, &queue, &data), up, &tex, 0, at(0, 0, 1), extent);
    let down = layout(8, Some(256), Some(4));
    assert_same_texels(&data, up, &download(&device, &queue, &tex, 0, at(0, 0, 1), extent, down, 4096), down, extent);
}

#[test]
fn keep_a_single_row_copy_needs_no_aligned_bytes_per_row() {
    let (device, queue) = gpu();
    let tex = rgba(&device, size(8, 4, 1), 1);
    let extent = size(3, 1, 1);
    let up = layout(4, None, None);
    let data = pattern(64, 5);
    upload(&device, &queue, &filled(&device, &queue, &data), up, &tex, 0, at(5, 3, 0), extent);
    let down = layout(0, None, None);
    assert_same_texels(&data, up, &download(&device, &queue, &tex, 0, at(5, 3, 0), extent, down, 12), down, extent);
}

#[test]
fn keep_queue_write_texture_staged_honours_rows_per_image() {
    let (device, queue) = gpu();
    // COPY_SRC keeps it Private, so the write is staged through `buffer_to_texture`.
    let tex = rgba(&device, size(8, 4, 2), 1);
    let extent = size(3, 4, 2);
    let up = layout(4, Some(20), Some(6));
    let data = pattern(4 + 20 * 6 + 20 * 3 + 12, 7);
    queue.write_texture(tex.as_image_copy(), &data, up, extent);
    let down = layout(0, Some(256), Some(4));
    assert_same_texels(&data, up, &download(&device, &queue, &tex, 0, Origin3d::ZERO, extent, down, 256 * 8), down, extent);
}

#[test]
fn keep_texture_to_texture_copies_regions_between_layers_and_mips() {
    let (device, queue) = gpu();
    let src = rgba(&device, size(8, 8, 2), 2);
    let dst = rgba(&device, size(8, 8, 3), 2);
    let whole = layout(0, Some(256), Some(8));
    let data = pattern(256 * 16, 11);
    upload(&device, &queue, &filled(&device, &queue, &data), whole, &src, 0, Origin3d::ZERO, size(8, 8, 2));
    upload(&device, &queue, &filled(&device, &queue, &data), whole, &src, 1, Origin3d::ZERO, size(4, 4, 2));
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_texture(image(&src, 0, at(2, 2, 1)), image(&dst, 0, at(4, 0, 2)), size(4, 4, 1));
    enc.copy_texture_to_texture(image(&src, 1, Origin3d::ZERO), image(&dst, 1, at(0, 0, 1)), size(4, 4, 2));
    queue.submit([enc.finish()]);
    let down = layout(0, Some(256), Some(4));
    let got = download(&device, &queue, &dst, 0, at(4, 0, 2), size(4, 4, 1), down, 1024);
    let from = layout(offset_of(whole, size(8, 8, 2), 2, 2, 1) as u64, Some(256), Some(8));
    assert_same_texels(&data, from, &got, down, size(4, 4, 1));
    let got = download(&device, &queue, &dst, 1, at(0, 0, 1), size(4, 4, 2), down, 2048);
    assert_same_texels(&data, whole, &got, down, size(4, 4, 2));
}

/// Before, the two sides' blits were zipped: one blit of every depth slice into a single layer.
#[test]
fn a_3d_texture_copies_to_and_from_a_2d_array_one_slice_per_layer() {
    let (device, queue) = gpu();
    let volume = texture(&device, TextureFormat::Rgba8Unorm, TextureDimension::D3, size(4, 4, 4), 1, T::COPY_SRC | T::COPY_DST);
    let array = rgba(&device, size(4, 4, 3), 1);
    let back = texture(&device, TextureFormat::Rgba8Unorm, TextureDimension::D3, size(4, 4, 4), 1, T::COPY_SRC | T::COPY_DST);
    let whole = layout(0, Some(256), Some(4));
    let data = pattern(256 * 16, 23);
    upload(&device, &queue, &filled(&device, &queue, &data), whole, &volume, 0, Origin3d::ZERO, size(4, 4, 4));
    let mut enc = device.create_command_encoder(&Default::default());
    // Depth slices 1..4 into layers 0..3, then those layers into slices 0..3 of another volume.
    enc.copy_texture_to_texture(image(&volume, 0, at(0, 0, 1)), image(&array, 0, Origin3d::ZERO), size(4, 4, 3));
    queue.submit([enc.finish()]);
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_texture(image(&array, 0, Origin3d::ZERO), image(&back, 0, Origin3d::ZERO), size(4, 4, 3));
    queue.submit([enc.finish()]);
    let from = layout(offset_of(whole, size(4, 4, 4), 0, 0, 1) as u64, Some(256), Some(4));
    assert_same_texels(&data, from, &download(&device, &queue, &array, 0, Origin3d::ZERO, size(4, 4, 3), whole, 256 * 12), whole, size(4, 4, 3));
    assert_same_texels(&data, from, &download(&device, &queue, &back, 0, Origin3d::ZERO, size(4, 4, 3), whole, 256 * 12), whole, size(4, 4, 3));
}

#[test]
fn keep_buffer_to_buffer_copies_exact_bytes_at_offsets() {
    let (device, queue) = gpu();
    let data = pattern(64, 13);
    let src = filled(&device, &queue, &data);
    let dst = buffer(&device, 64, B::COPY_SRC | B::COPY_DST);
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_buffer_to_buffer(&src, 8, &dst, 24, 16);
    queue.submit([enc.finish()]);
    let mut want = vec![0; 64];
    want[24..40].copy_from_slice(&data[8..24]);
    assert_eq!(read(&device, &queue, &dst), want);
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_buffer_to_buffer(&src, 32, &dst, 0, None);
    queue.submit([enc.finish()]);
    want[0..32].copy_from_slice(&data[32..]);
    assert_eq!(read(&device, &queue, &dst), want, "an unset size copies the rest of the source");
}

#[test]
fn keep_zero_size_copies_write_nothing() {
    let (device, queue) = gpu();
    let src = filled(&device, &queue, &pattern(1024, 17));
    let dst = buffer(&device, 1024, B::COPY_SRC | B::COPY_DST);
    let (from, to) = (rgba(&device, size(8, 4, 1), 1), rgba(&device, size(8, 4, 1), 1));
    upload(&device, &queue, &src, layout(0, Some(256), Some(4)), &from, 0, Origin3d::ZERO, size(8, 4, 1));
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_buffer_to_buffer(&src, 0, &dst, 0, 0);
    enc.copy_buffer_to_buffer(&src, 1024, &dst, 0, None);
    for empty in [size(0, 4, 1), size(8, 0, 1), size(8, 4, 0)] {
        let l = layout(0, Some(256), Some(4));
        enc.copy_buffer_to_texture(wgpu::TexelCopyBufferInfo { buffer: &src, layout: l }, image(&to, 0, Origin3d::ZERO), empty);
        enc.copy_texture_to_buffer(image(&from, 0, Origin3d::ZERO), wgpu::TexelCopyBufferInfo { buffer: &dst, layout: l }, empty);
        enc.copy_texture_to_texture(image(&from, 0, Origin3d::ZERO), image(&to, 0, Origin3d::ZERO), empty);
    }
    queue.submit([enc.finish()]);
    assert!(read(&device, &queue, &dst).iter().all(|&b| b == 0), "no copy wrote the buffer");
    let whole = download(&device, &queue, &to, 0, Origin3d::ZERO, size(8, 4, 1), layout(0, Some(256), Some(4)), 1024);
    assert!(whole.iter().all(|&b| b == 0), "no copy wrote the texture");
}

#[test]
fn keep_texture_copies_between_srgb_variants_layers_of_one_texture_and_whole_depth() {
    let (device, queue) = gpu();
    let tex = rgba(&device, size(4, 4, 2), 2);
    let srgb = texture(&device, TextureFormat::Rgba8UnormSrgb, TextureDimension::D2, size(4, 4, 1), 1, T::COPY_SRC | T::COPY_DST);
    let data = pattern(256 * 4, 19);
    let whole = layout(0, Some(256), Some(4));
    upload(&device, &queue, &filled(&device, &queue, &data), whole, &tex, 0, Origin3d::ZERO, size(4, 4, 1));
    // Onto another layer and another mip of the same texture, then from that layer, in a later
    // command buffer, to its sRGB twin.
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_texture(image(&tex, 0, Origin3d::ZERO), image(&tex, 0, at(0, 0, 1)), size(4, 4, 1));
    enc.copy_texture_to_texture(image(&tex, 0, Origin3d::ZERO), image(&tex, 1, Origin3d::ZERO), size(2, 2, 1));
    queue.submit([enc.finish()]);
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_texture(image(&tex, 0, at(0, 0, 1)), srgb.as_image_copy(), size(4, 4, 1));
    queue.submit([enc.finish()]);
    let got = download(&device, &queue, &srgb, 0, Origin3d::ZERO, size(4, 4, 1), whole, 1024);
    assert_same_texels(&data, whole, &got, whole, size(4, 4, 1));
    let depth = |usage| texture(&device, TextureFormat::Depth32Float, TextureDimension::D2, size(8, 8, 2), 1, usage);
    let (src, dst) = (depth(T::COPY_SRC | T::RENDER_ATTACHMENT), depth(T::COPY_DST | T::RENDER_ATTACHMENT));
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_texture(image(&src, 0, at(0, 0, 1)), image(&dst, 0, Origin3d::ZERO), size(8, 8, 1));
    queue.submit([enc.finish()]);
}

// Each copy below is invalid, so wgpu-core's validation would refuse it; each panics before
// the encoder records a blit.

#[track_caller]
fn copy_buffers(src_usage: B, dst_usage: B, (src_len, from): (u64, u64), (dst_len, to): (u64, u64), len: Option<u64>) {
    let (device, _queue) = gpu();
    let src = buffer(&device, src_len, src_usage);
    let dst = buffer(&device, dst_len, dst_usage);
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_buffer_to_buffer(&src, from, &dst, to, len);
}

#[test]
#[should_panic(expected = "copy_buffer_to_buffer: invalid copy (SameBuffer)")]
fn reject_a_buffer_copied_into_itself() {
    let (device, _queue) = gpu();
    let buf = buffer(&device, 64, B::COPY_SRC | B::COPY_DST);
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_buffer_to_buffer(&buf, 0, &buf, 32, 16);
}

#[test]
#[should_panic(expected = "copy_buffer_to_buffer: invalid copy (UnalignedBuffer)")]
fn reject_an_unaligned_buffer_copy_size() { copy_buffers(B::COPY_SRC, B::COPY_DST, (64, 0), (64, 0), Some(6)) }

#[test]
#[should_panic(expected = "copy_buffer_to_buffer: invalid copy (UnalignedBuffer)")]
fn reject_an_unaligned_buffer_copy_offset() { copy_buffers(B::COPY_SRC, B::COPY_DST, (64, 2), (64, 0), Some(8)) }

#[test]
#[should_panic(expected = "copy_buffer_to_buffer: invalid copy (Usage)")]
fn reject_a_buffer_copy_without_copy_src() { copy_buffers(B::COPY_DST, B::COPY_DST, (64, 0), (64, 0), Some(8)) }

#[test]
#[should_panic(expected = "copy_buffer_to_buffer: invalid copy (OutOfBounds)")]
fn reject_a_buffer_copy_past_the_source() { copy_buffers(B::COPY_SRC, B::COPY_DST, (64, 32), (256, 0), Some(64)) }

#[test]
#[should_panic(expected = "copy_buffer_to_buffer: invalid copy (OutOfBounds)")]
fn reject_a_buffer_copy_past_the_destination() { copy_buffers(B::COPY_SRC, B::COPY_DST, (256, 0), (64, 32), Some(64)) }

#[test]
#[should_panic(expected = "copy_buffer_to_buffer: invalid copy (OutOfBounds)")]
fn reject_a_source_offset_past_the_end_with_an_unset_size() { copy_buffers(B::COPY_SRC, B::COPY_DST, (64, 128), (64, 0), None) }

#[test]
#[should_panic(expected = "copy_buffer_to_buffer: invalid copy (OutOfBounds)")]
fn reject_a_buffer_copy_whose_end_wraps() { copy_buffers(B::COPY_SRC, B::COPY_DST, (64, 0), (64, u64::MAX - 3), Some(8)) }

#[track_caller]
fn to_texture(len: u64, l: TexelCopyBufferLayout, mip: u32, origin: Origin3d, extent: Extent3d) {
    let (device, _queue) = gpu();
    let src = buffer(&device, len, B::COPY_SRC);
    let tex = rgba(&device, size(8, 4, 2), 2);
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_buffer_to_texture(wgpu::TexelCopyBufferInfo { buffer: &src, layout: l }, image(&tex, mip, origin), extent);
}

#[track_caller]
fn from_texture(len: u64, l: TexelCopyBufferLayout, mip: u32, origin: Origin3d, extent: Extent3d) {
    let (device, _queue) = gpu();
    let dst = buffer(&device, len, B::COPY_DST);
    let tex = rgba(&device, size(8, 4, 2), 2);
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(image(&tex, mip, origin), wgpu::TexelCopyBufferInfo { buffer: &dst, layout: l }, extent);
}

#[test]
#[should_panic(expected = "copy_buffer_to_texture: invalid copy (UnalignedBytesPerRow)")]
fn reject_an_encoder_copy_with_unaligned_bytes_per_row() { to_texture(4096, layout(0, Some(32), None), 0, Origin3d::ZERO, size(8, 4, 1)) }

#[test]
#[should_panic(expected = "copy_texture_to_buffer: invalid copy (UnspecifiedBytesPerRow)")]
fn reject_a_multi_row_copy_without_bytes_per_row() { from_texture(4096, layout(0, None, None), 0, Origin3d::ZERO, size(8, 4, 1)) }

#[test]
#[should_panic(expected = "copy_buffer_to_texture: invalid copy (UnspecifiedRowsPerImage)")]
fn reject_a_multi_layer_copy_without_rows_per_image() { to_texture(4096, layout(0, Some(256), None), 0, Origin3d::ZERO, size(8, 4, 2)) }

#[test]
#[should_panic(expected = "copy_buffer_to_texture: invalid copy (RowsPerImage)")]
fn reject_a_short_rows_per_image() { to_texture(4096, layout(0, Some(256), Some(3)), 0, Origin3d::ZERO, size(8, 4, 2)) }

#[test]
#[should_panic(expected = "copy_buffer_to_texture: invalid copy (UnalignedOffset)")]
fn reject_a_buffer_offset_off_the_texel_size() { to_texture(4096, layout(2, None, None), 0, Origin3d::ZERO, size(1, 1, 1)) }

#[test]
#[should_panic(expected = "copy_buffer_to_texture: invalid copy (DataTooShort)")]
fn reject_a_copy_past_the_end_of_the_source_buffer() { to_texture(256 * 3, layout(0, Some(256), Some(4)), 0, Origin3d::ZERO, size(8, 4, 1)) }

#[test]
#[should_panic(expected = "copy_texture_to_buffer: invalid copy (DataTooShort)")]
fn reject_a_copy_past_the_end_of_the_destination_buffer() { from_texture(1024, layout(1024 - 28, None, None), 0, Origin3d::ZERO, size(8, 1, 1)) }

#[test]
#[should_panic(expected = "copy_texture_to_buffer: invalid copy (Overflow)")]
fn reject_an_offset_that_overflows() { from_texture(1024, layout(u64::MAX - 3, None, None), 0, Origin3d::ZERO, size(8, 1, 1)) }

#[test]
#[should_panic(expected = "copy_texture_to_buffer: invalid copy (OutOfBounds)")]
fn reject_a_region_past_the_texture() { from_texture(4096, layout(0, Some(256), Some(4)), 0, at(4, 0, 0), size(8, 4, 1)) }

#[test]
#[should_panic(expected = "copy_texture_to_buffer: invalid copy (OutOfBounds)")]
fn reject_layers_past_the_texture() { from_texture(4096, layout(0, Some(256), Some(4)), 0, at(0, 0, 1), size(8, 4, 2)) }

#[test]
#[should_panic(expected = "copy_buffer_to_texture: invalid copy (OutOfBounds)")]
fn reject_a_region_past_a_smaller_mip() { to_texture(4096, layout(0, Some(256), Some(4)), 1, Origin3d::ZERO, size(8, 4, 1)) }

#[test]
#[should_panic(expected = "copy_buffer_to_texture: invalid copy (Mip)")]
fn reject_a_missing_mip_level() { to_texture(4096, layout(0, None, None), 2, Origin3d::ZERO, size(1, 1, 1)) }

#[test]
#[should_panic(expected = "copy_buffer_to_texture: invalid copy (Usage)")]
fn reject_a_buffer_to_texture_copy_without_copy_dst() {
    let (device, _queue) = gpu();
    let src = buffer(&device, 256, B::COPY_SRC);
    let tex = texture(&device, TextureFormat::Rgba8Unorm, TextureDimension::D2, size(4, 4, 1), 1, T::COPY_SRC | T::TEXTURE_BINDING);
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_buffer_to_texture(wgpu::TexelCopyBufferInfo { buffer: &src, layout: layout(0, None, None) }, tex.as_image_copy(), size(1, 1, 1));
}

#[track_caller]
fn copy_textures(device: &wgpu::Device, src: &wgpu::Texture, (from_mip, from): (u32, Origin3d), dst: &wgpu::Texture, (to_mip, to): (u32, Origin3d), extent: Extent3d) {
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_texture(image(src, from_mip, from), image(dst, to_mip, to), extent);
}

#[test]
#[should_panic(expected = "copy_texture_to_texture: invalid copy (Formats)")]
fn reject_a_texture_copy_between_formats() {
    let (device, _queue) = gpu();
    let src = rgba(&device, size(4, 4, 1), 1);
    let dst = texture(&device, TextureFormat::Bgra8Unorm, TextureDimension::D2, size(4, 4, 1), 1, T::COPY_DST);
    copy_textures(&device, &src, (0, Origin3d::ZERO), &dst, (0, Origin3d::ZERO), size(4, 4, 1));
}

#[test]
#[should_panic(expected = "copy_texture_to_texture: invalid copy (Samples)")]
fn reject_a_texture_copy_between_sample_counts() {
    let (device, _queue) = gpu();
    let src = texture(&device, TextureFormat::Rgba8Unorm, TextureDimension::D2, size(4, 4, 1), 1, T::COPY_SRC | T::RENDER_ATTACHMENT);
    let dst = device.create_texture(&wgpu::TextureDescriptor {
        label: None, size: size(4, 4, 1), mip_level_count: 1, sample_count: 4, dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm, usage: T::COPY_DST | T::RENDER_ATTACHMENT, view_formats: &[],
    });
    copy_textures(&device, &src, (0, Origin3d::ZERO), &dst, (0, Origin3d::ZERO), size(4, 4, 1));
}

#[test]
#[should_panic(expected = "copy_texture_to_texture: invalid copy (OutOfBounds)")]
fn reject_a_texture_copy_past_the_destination() {
    let (device, _queue) = gpu();
    let (src, dst) = (rgba(&device, size(8, 8, 1), 1), rgba(&device, size(4, 4, 1), 1));
    copy_textures(&device, &src, (0, Origin3d::ZERO), &dst, (0, at(1, 0, 0)), size(4, 4, 1));
}

#[test]
#[should_panic(expected = "copy_texture_to_texture: invalid copy (Mip)")]
fn reject_a_texture_copy_from_a_missing_mip() {
    let (device, _queue) = gpu();
    let (src, dst) = (rgba(&device, size(8, 8, 1), 2), rgba(&device, size(8, 8, 1), 1));
    copy_textures(&device, &src, (2, Origin3d::ZERO), &dst, (0, Origin3d::ZERO), size(1, 1, 1));
}

#[test]
#[should_panic(expected = "copy_texture_to_texture: invalid copy (SameSubresource)")]
fn reject_a_texture_copy_onto_the_same_layer() {
    let (device, _queue) = gpu();
    let tex = rgba(&device, size(8, 8, 2), 1);
    copy_textures(&device, &tex, (0, Origin3d::ZERO), &tex, (0, at(4, 4, 0)), size(4, 4, 1));
}

#[test]
#[should_panic(expected = "copy_texture_to_texture: invalid copy (Usage)")]
fn reject_a_texture_copy_without_copy_src() {
    let (device, _queue) = gpu();
    let src = texture(&device, TextureFormat::Rgba8Unorm, TextureDimension::D2, size(4, 4, 1), 1, T::COPY_DST | T::TEXTURE_BINDING);
    let dst = rgba(&device, size(4, 4, 1), 1);
    copy_textures(&device, &src, (0, Origin3d::ZERO), &dst, (0, Origin3d::ZERO), size(4, 4, 1));
}

#[test]
#[should_panic(expected = "copy_texture_to_texture: invalid copy (PartialCopy)")]
fn reject_a_partial_depth_texture_copy() {
    let (device, _queue) = gpu();
    let depth = |usage| texture(&device, TextureFormat::Depth32Float, TextureDimension::D2, size(8, 8, 1), 1, usage);
    let (src, dst) = (depth(T::COPY_SRC | T::RENDER_ATTACHMENT), depth(T::COPY_DST | T::RENDER_ATTACHMENT));
    copy_textures(&device, &src, (0, Origin3d::ZERO), &dst, (0, Origin3d::ZERO), size(4, 4, 1));
}

#[test]
fn keep_clear_buffer_zeroes_exactly_its_range() {
    let (device, queue) = gpu();
    let data = pattern(64, 29);
    let buf = filled(&device, &queue, &data);
    let mut want = data.clone();
    let mut enc = device.create_command_encoder(&Default::default());
    enc.clear_buffer(&buf, 16, Some(32));
    queue.submit([enc.finish()]);
    want[16..48].fill(0);
    assert_eq!(read(&device, &queue, &buf), want);
    let mut enc = device.create_command_encoder(&Default::default());
    enc.clear_buffer(&buf, 56, None);
    // Empty clears, at the start and at the end.
    enc.clear_buffer(&buf, 0, Some(0));
    enc.clear_buffer(&buf, 64, None);
    queue.submit([enc.finish()]);
    want[56..].fill(0);
    assert_eq!(read(&device, &queue, &buf), want, "an unset size clears the rest; empty clears clear nothing");
}

#[track_caller]
fn clear(usage: B, len: u64, offset: u64, size: Option<u64>) {
    let (device, _queue) = gpu();
    let buf = buffer(&device, len, usage);
    let mut enc = device.create_command_encoder(&Default::default());
    enc.clear_buffer(&buf, offset, size);
}

/// Before, an offset past the end wrapped `raw.size - offset` (a debug-build overflow panic).
#[test]
#[should_panic(expected = "clear_buffer: invalid clear (OutOfBounds)")]
fn reject_a_clear_offset_past_the_end() { clear(B::COPY_DST, 64, 128, None) }

/// Before, `fillBuffer` wrote past the end of the buffer.
#[test]
#[should_panic(expected = "clear_buffer: invalid clear (OutOfBounds)")]
fn reject_a_clear_past_the_end() { clear(B::COPY_DST, 64, 32, Some(64)) }

#[test]
#[should_panic(expected = "clear_buffer: invalid clear (OutOfBounds)")]
fn reject_an_empty_clear_past_the_end() { clear(B::COPY_DST, 64, 128, Some(0)) }

#[test]
#[should_panic(expected = "clear_buffer: invalid clear (UnalignedBuffer)")]
fn reject_an_unaligned_clear_offset() { clear(B::COPY_DST, 64, 2, Some(8)) }

#[test]
#[should_panic(expected = "clear_buffer: invalid clear (UnalignedBuffer)")]
fn reject_an_unaligned_clear_size() { clear(B::COPY_DST, 64, 0, Some(6)) }

#[test]
#[should_panic(expected = "clear_buffer: invalid clear (Usage)")]
fn reject_a_clear_without_copy_dst() { clear(B::COPY_SRC, 64, 0, None) }

/// A compute pass whose boundaries sample timestamps 0 and 1 of a set of 4.
fn sampled_queries(device: &wgpu::Device, queue: &wgpu::Queue) -> wgpu::QuerySet {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: None, source: wgpu::ShaderSource::Wgsl("@compute @workgroup_size(1) fn noop() {}".into()),
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[], immediate_size: 0 });
    let noop = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: None, layout: Some(&layout), module: &module, entry_point: None, compilation_options: Default::default(), cache: None,
    });
    let queries = device.create_query_set(&wgpu::QuerySetDescriptor { label: None, ty: wgpu::QueryType::Timestamp, count: 4 });
    let mut enc = device.create_command_encoder(&Default::default());
    {
        let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: None, timestamp_writes: Some(wgpu::ComputePassTimestampWrites {
            query_set: &queries, beginning_of_pass_write_index: Some(0), end_of_pass_write_index: Some(1) }) });
        pass.set_pipeline(&noop);
        pass.dispatch_workgroups(1, 1, 1);
    }
    let index = queue.submit([enc.finish()]);
    device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None }).unwrap();
    queries
}

#[test]
#[cfg_attr(target_abi = "sim", ignore = "the iOS simulator samples no GPU counters")]
fn keep_resolve_query_set_writing_only_its_range() {
    let Some((device, queue)) = timed() else { return };
    let queries = sampled_queries(&device, &queue);
    let data = pattern(512, 31);
    let dst = buffer(&device, 512, B::QUERY_RESOLVE | B::COPY_SRC | B::COPY_DST);
    queue.write_buffer(&dst, 0, &data);
    let mut enc = device.create_command_encoder(&Default::default());
    enc.resolve_query_set(&queries, 0..2, &dst, 256);
    // Empty ranges, at the end of the set and at the end of the buffer.
    enc.resolve_query_set(&queries, 4..4, &dst, 0);
    enc.resolve_query_set(&queries, 0..0, &dst, 512);
    queue.submit([enc.finish()]);
    let got = read(&device, &queue, &dst);
    assert_eq!(&got[..256], &data[..256], "the bytes before the range");
    assert_eq!(&got[272..], &data[272..], "the bytes after the range");
    let ticks: Vec<u64> = got[256..272].as_chunks::<8>().0.iter().map(|b| u64::from_le_bytes(*b)).collect();
    assert!(ticks[0] != 0 && ticks[0] <= ticks[1], "the pass's boundaries, in order: {ticks:?}");
}

/// Calls `resolve_query_set` with invalid arguments and asserts it panics with `expected`,
/// skipping cleanly when the host Metal adapter does not expose `TIMESTAMP_QUERY` (such as
/// paravirtualized macOS CI GPUs). Pure validation is always covered by
/// `write_check_tests::query_resolves_match_wgpu_core`.
#[track_caller]
fn reject_resolve(usage: B, len: u64, range: std::ops::Range<u32>, offset: u64, expected: &str) {
    let Some((device, _queue)) = timed() else { return };
    let queries = device.create_query_set(&wgpu::QuerySetDescriptor { label: None, ty: wgpu::QueryType::Timestamp, count: 4 });
    let dst = buffer(&device, len, usage);
    let Err(err) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut enc = device.create_command_encoder(&Default::default());
        enc.resolve_query_set(&queries, range, &dst, offset);
    })) else {
        panic!("resolve_query_set should panic ({expected})");
    };
    let msg = err
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| err.downcast_ref::<&str>().copied())
        .unwrap_or("");
    assert!(msg.contains(expected), "expected panic containing {expected:?}, got {msg:?}");
}

#[test]
#[cfg_attr(target_abi = "sim", ignore = "the iOS simulator samples no GPU counters")]
fn reject_a_resolve_at_an_unaligned_offset() {
    reject_resolve(B::QUERY_RESOLVE, 1024, 0..2, 8, "resolve_query_set: invalid resolve (UnalignedResolve)");
}

#[test]
#[cfg_attr(target_abi = "sim", ignore = "the iOS simulator samples no GPU counters")]
fn reject_a_resolve_without_query_resolve() {
    reject_resolve(B::COPY_DST | B::COPY_SRC, 1024, 0..2, 0, "resolve_query_set: invalid resolve (Usage)");
}

/// Before, `resolveCounters` read past the end of the counter sample buffer.
#[test]
#[cfg_attr(target_abi = "sim", ignore = "the iOS simulator samples no GPU counters")]
fn reject_a_resolve_past_the_query_set() {
    reject_resolve(B::QUERY_RESOLVE, 1024, 2..6, 0, "resolve_query_set: invalid resolve (QueryRange)");
}

#[test]
#[cfg_attr(target_abi = "sim", ignore = "the iOS simulator samples no GPU counters")]
fn reject_an_empty_resolve_past_the_query_set() {
    reject_resolve(B::QUERY_RESOLVE, 1024, 5..5, 0, "resolve_query_set: invalid resolve (QueryRange)");
}

/// Before, `resolveCounters` wrote past the end of the destination.
#[test]
#[cfg_attr(target_abi = "sim", ignore = "the iOS simulator samples no GPU counters")]
fn reject_a_resolve_past_the_destination() {
    reject_resolve(B::QUERY_RESOLVE, 256 + 24, 0..4, 256, "resolve_query_set: invalid resolve (OutOfBounds)");
}
