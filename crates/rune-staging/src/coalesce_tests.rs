//! Unit tests for contiguous `Pending::Write` coalescing in `Staging::write_buffer`.

#![cfg(not(target_arch = "wasm32"))]

use super::*;

#[test]
fn contiguous_buffer_writes_coalesce_into_single_pending_copy() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let dst = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("coalesce dst"),
        size: 512,
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let staging = Staging::new(&device, &queue);

    let a = [0x11u8; 64];
    let b = [0x22u8; 64];
    let c = [0x33u8; 64];
    let d = [0x44u8; 64];
    staging.write_buffer(&dst, 0, &a);
    staging.write_buffer(&dst, 64, &b);
    staging.write_buffer(&dst, 128, &c);
    staging.write_buffer(&dst, 192, &d);

    {
        let s = staging.lock();
        assert_eq!(s.pending.len(), 1, "4 contiguous writes must coalesce into 1 copy");
        match &s.pending[0] {
            Pending::Write { offset, size, dst: Dst::Buffer(buf, dst_offset), .. } => {
                assert_eq!(*buf, dst);
                assert_eq!(*offset, 0);
                assert_eq!(*dst_offset, 0);
                assert_eq!(*size, 256);
            }
            _ => panic!("expected coalesced buffer write"),
        }
    }

    let readback = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("coalesce readback"),
        size: 256,
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    staging.flush(&mut enc);
    enc.copy_buffer_to_buffer(&dst, 0, &readback, 0, 256);
    queue.submit([enc.finish()]);
    readback.slice(..).map_async(rune_gpu::MapMode::Read, |_| {});
    device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    let got = readback.slice(..).get_mapped_range().expect("mapped").to_vec();
    readback.unmap();

    assert_eq!(&got[0..64], &a);
    assert_eq!(&got[64..128], &b);
    assert_eq!(&got[128..192], &c);
    assert_eq!(&got[192..256], &d);
}

#[test]
fn non_contiguous_or_interleaved_writes_do_not_coalesce() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let dst_a = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("coalesce dst a"),
        size: CHUNK + 1024,
        usage: rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let dst_b = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("coalesce dst b"),
        size: 1024,
        usage: rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let tex = crate::tests::texture(&device, 64, 1);
    let staging = Staging::new(&device, &queue);
    let block = [0x5Au8; 64];

    // 1. Gap in destination offset (0..64, then 128..192) -> 2 entries.
    staging.write_buffer(&dst_a, 0, &block);
    staging.write_buffer(&dst_a, 128, &block);
    // 2. Backwards/overlapping destination offset (64..128 after 128..192) -> 3 entries.
    staging.write_buffer(&dst_a, 64, &block);
    // 3. Different destination buffer at matching offset (128..192 on dst_b) -> 4 entries.
    staging.write_buffer(&dst_b, 128, &block);
    // 4. Interleaved texture rect between contiguous dst_b writes -> 6 entries.
    staging.write_texture_rect(&tex, 0, 0, 64, 1, &[0x77u8; 64 * 4]);
    staging.write_buffer(&dst_b, 192, &block);
    assert_eq!(staging.lock().pending.len(), 6);
    crate::tests::flush_and_wait(&device, &queue, &staging);

    // 5. Chunk rollover: contiguous destination offsets across two distinct staging chunks must
    //    NOT merge because their source buffers differ.
    let almost_chunk = vec![0xAAu8; (CHUNK - 64) as usize];
    staging.write_buffer(&dst_a, 0, &almost_chunk);
    staging.write_buffer(&dst_a, CHUNK - 64, &[0xBBu8; 128]);
    assert_eq!(
        staging.lock().pending.len(),
        2,
        "writes spanning two staging chunks must stay separate copies",
    );
    crate::tests::flush_and_wait(&device, &queue, &staging);

    // 6. After `record()`, pending drains cleanly so a subsequent contiguous write starts fresh.
    let mut enc = device.create_command_encoder(&Default::default());
    staging.write_buffer(&dst_b, 0, &block);
    staging.write_buffer(&dst_b, 64, &block);
    assert_eq!(staging.lock().pending.len(), 1);
    staging.record(&mut enc);
    assert_eq!(staging.lock().pending.len(), 0);
    staging.write_buffer(&dst_b, 128, &block);
    assert_eq!(staging.lock().pending.len(), 1);
    staging.flush(&mut enc);
    queue.submit([enc.finish()]);
    device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
}

#[test]
fn write_batch_matches_individual_write_buffer_pending_and_readback_bit_for_bit() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let make_dst = |label| {
        device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some(label),
            size: 1024,
            usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        })
    };
    let dst_indiv = make_dst("indiv dst");
    let dst_batch = make_dst("batch dst");
    let staging_indiv = Staging::new(&device, &queue);
    let staging_batch = Staging::new(&device, &queue);

    // Empty batch and empty slices must leave staging untouched and unbusy.
    {
        let mut batch = staging_batch.write_batch();
        batch.write_buffer(&dst_batch, 0, &[]);
    }
    assert!(!staging_batch.busy());
    assert_eq!(staging_batch.stats(), Stats::default());

    let writes: &[(u64, &[u8])] = &[
        (0, &[0x11u8; 64]),
        (64, &[0x22u8; 64]),
        (128, &[0x33u8; 64]),
        (256, &[0x44u8; 64]),
        (320, &[0x55u8; 64]),
        (512, &[0x66u8; 128]),
        (192, &[0x77u8; 64]),
    ];
    for &(off, data) in writes {
        staging_indiv.write_buffer(&dst_indiv, off, data);
    }
    {
        let mut batch = staging_batch.write_batch();
        for &(off, data) in writes {
            batch.write_buffer(&dst_batch, off, data);
        }
    }

    // Pending copy shapes and stats must match bit-for-bit.
    assert_eq!(staging_batch.stats(), staging_indiv.stats());
    let pending_shape = |staging: &Staging| -> Vec<(u64, u64, u64)> {
        let s = staging.lock();
        s.pending
            .iter()
            .map(|p| match p {
                Pending::Write { offset, size, dst: Dst::Buffer(_, dst_off), .. } => {
                    (*offset, *size, *dst_off)
                }
                _ => panic!("expected Pending::Write to buffer"),
            })
            .collect()
    };
    let shape_indiv = pending_shape(&staging_indiv);
    let shape_batch = pending_shape(&staging_batch);
    assert_eq!(shape_batch, shape_indiv);
    // 0..192 coalesces (1), 256..384 coalesces (2), 512..640 (3), 192..256 (4).
    assert_eq!(shape_batch.len(), 4);

    let read_back = |staging: &Staging, dst: &rune_gpu::Buffer| -> Vec<u8> {
        let rb = device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("batch parity readback"),
            size: 640,
            usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = device.create_command_encoder(&Default::default());
        staging.flush(&mut enc);
        enc.copy_buffer_to_buffer(dst, 0, &rb, 0, 640);
        queue.submit([enc.finish()]);
        rb.slice(..).map_async(rune_gpu::MapMode::Read, |_| {});
        device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
        let out = rb.slice(..).get_mapped_range().expect("mapped").to_vec();
        rb.unmap();
        out
    };
    let got_indiv = read_back(&staging_indiv, &dst_indiv);
    let got_batch = read_back(&staging_batch, &dst_batch);
    assert_eq!(got_batch, got_indiv);
}

#[test]
fn write_batch_handles_chunk_rollover_identically_to_write_buffer() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let dst = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("batch rollover dst"),
        size: CHUNK + 1024,
        usage: rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let staging = Staging::new(&device, &queue);
    let almost_chunk = vec![0xAAu8; (CHUNK - 64) as usize];
    {
        let mut batch = staging.write_batch();
        batch.write_buffer(&dst, 0, &almost_chunk);
        batch.write_buffer(&dst, CHUNK - 64, &[0xBBu8; 128]);
    }
    assert_eq!(staging.lock().pending.len(), 2);
    assert_eq!(staging.stats().writes, 2);
    assert_eq!(staging.stats().bytes, CHUNK + 64);
    crate::tests::flush_and_wait(&device, &queue, &staging);
}

mod cpu_heap_tests {
    use crate::{CHUNK, Staging};

    #[test]
    fn cpu_heap_bytes_tracks_bookkeeping_separately_from_gpu_logical_chunks() {
        let Some((device, queue)) = crate::tests::gpu() else { return };
        let staging = Staging::new(&device, &queue);
        let base = staging.cpu_heap_bytes();
        assert!(base > 0 && base < CHUNK as usize);
        let dst = device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("cpu_heap_bytes dst"),
            size: 4096,
            usage: rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        for i in 0..16u64 {
            staging.write_buffer(&dst, i * 64, &[0x5Au8; 64]);
        }
        let after = staging.cpu_heap_bytes();
        assert!(after > base && after < CHUNK as usize);
        assert!(staging.residency().allocated_bytes >= CHUNK);
        crate::tests::flush_and_wait(&device, &queue, &staging);
    }
}

#[test]
fn record_holds_active_chunks_across_max_pending_and_tracks_recorded_textures() {
    use std::future::Future;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    let Some((device, queue)) = crate::tests::gpu() else { return };
    let scope = device.push_error_scope(rune_gpu::ErrorFilter::Validation);
    let staging = Staging::new(&device, &queue);
    let tex = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("record hazard src tex"),
        size: rune_gpu::Extent3d { width: 64, height: 2, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: rune_gpu::TextureFormat::Rgba8Unorm,
        usage: rune_gpu::TextureUsages::COPY_DST | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let copy_dst_tex = crate::tests::texture(&device, 64, 2);
    let other_tex = crate::tests::texture(&device, 64, 1);
    let small_dst = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("record small dst"),
        size: 256,
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let big_dst = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("record big dst"),
        size: MAX_PENDING + 16 * 1024,
        usage: rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let readback = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("record readback"),
        size: 256,
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let mut enc = device.create_command_encoder(&Default::default());
    staging.write_buffer(&small_dst, 0, &[0x3Cu8; 64]);
    staging.write_texture_rect(&tex, 0, 0, 64, 1, &[0x9Au8; 64 * 4]);
    staging.copy_texture_rows(&tex, &copy_dst_tex, 1);
    staging.record(&mut enc);

    assert!(staging.busy(), "record with active chunks must stay busy until flush");
    assert_eq!(staging.stats().submits, 0);
    let recorded_chunk_buf = {
        let s = staging.lock();
        assert!(s.recorded_active);
        assert!(s.pending.is_empty());
        assert!(!s.active.is_empty());
        assert!(s.has_pending_texture(&tex));
        assert!(s.has_pending_texture(&copy_dst_tex));
        assert!(!s.has_pending_texture(&other_tex));
        assert_eq!(s.recorded_textures.len(), 2);
        s.active[0].buffer.clone()
    };
    assert!(staging.cpu_heap_bytes() >= 2 * std::mem::size_of::<rune_gpu::Texture>());

    // A second record touching the same texture must not duplicate recorded_textures entries.
    staging.write_texture_rect(&tex, 0, 1, 64, 1, &[0x5Bu8; 64 * 4]);
    staging.record(&mut enc);
    assert_eq!(staging.lock().recorded_textures.len(), 2);

    // Crossing MAX_PENDING while recorded_active is true must NOT auto-submit or unmap the
    // chunk already referenced by `enc`.
    let half = (MAX_PENDING / 2 + 4096) as usize;
    let payload = vec![0x42u8; half];
    staging.write_buffer(&big_dst, 0, &payload);
    staging.write_buffer(&big_dst, half as u64, &payload);
    drop(payload);

    assert_eq!(staging.stats().submits, 0, "record must suppress MAX_PENDING auto-submit");
    {
        let s = staging.lock();
        assert!(s.recorded_active);
        assert!(s.pending_bytes > MAX_PENDING);
        assert!(
            s.active.iter().any(|c| c.buffer == recorded_chunk_buf),
            "previously recorded chunk must remain active until flush",
        );
        assert!(s.has_pending_texture(&tex));
        assert!(s.has_pending_texture(&copy_dst_tex));
    }

    staging.flush(&mut enc);
    assert!(!staging.busy());
    assert_eq!(staging.stats().submits, 0);
    {
        let s = staging.lock();
        assert!(!s.recorded_active);
        assert!(s.recorded_textures.is_empty());
        assert!(s.active.is_empty());
        assert!(!s.has_pending_texture(&tex));
        assert!(!s.has_pending_texture(&copy_dst_tex));
    }

    enc.copy_buffer_to_buffer(&small_dst, 0, &readback, 0, 64);
    queue.submit([enc.finish()]);
    readback.slice(..).map_async(rune_gpu::MapMode::Read, |_| {});
    device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    let got = readback.slice(..).get_mapped_range().expect("mapped").to_vec();
    readback.unmap();
    assert_eq!(&got[..64], &[0x3Cu8; 64]);

    // Empty flush fast-clear branch must also clear recorded_active and recorded_textures.
    {
        let mut s = staging.lock();
        s.recorded_active = true;
        s.recorded_textures.push(other_tex);
        staging.shared.atomics.busy.store(true, Ordering::Release);
    }
    let mut empty_enc = device.create_command_encoder(&Default::default());
    staging.flush(&mut empty_enc);
    {
        let s = staging.lock();
        assert!(!s.recorded_active);
        assert!(s.recorded_textures.is_empty());
    }

    let mut fut = pin!(scope.pop());
    let mut cx = Context::from_waker(Waker::noop());
    let err = fut.as_mut().poll(&mut cx);
    assert!(matches!(err, Poll::Ready(None)), "unexpected validation error: {err:?}");
}

#[test]
fn checked_texture_write_layout_handles_block_formats_and_padded_u32_overflow() {
    use crate::direct::{
        TextureWriteLayout, checked_copy_texture_rows_geometry, checked_texture_rows_height,
        checked_texture_write_layout,
    };
    use rune_gpu::{AstcBlock, AstcChannel, COPY_BYTES_PER_ROW_ALIGNMENT, TextureFormat};

    // Zero dimensions and zero-sized textures are rejected.
    assert_eq!(checked_texture_write_layout(TextureFormat::Rgba8Unorm, 16, 16, 0, 0, 0, 4), None);
    assert_eq!(checked_texture_write_layout(TextureFormat::Rgba8Unorm, 16, 16, 0, 0, 4, 0), None);
    assert_eq!(checked_texture_write_layout(TextureFormat::Rgba8Unorm, 0, 16, 0, 0, 1, 1), None);
    assert_eq!(checked_texture_write_layout(TextureFormat::Rgba8Unorm, 16, 0, 0, 0, 1, 1), None);
    assert_eq!(checked_texture_write_layout(TextureFormat::Bc1RgbaUnorm, 16, 16, 0, 0, 0, 4), None);
    assert_eq!(checked_texture_write_layout(TextureFormat::Bc1RgbaUnorm, 16, 16, 0, 0, 4, 0), None);
    assert_eq!(checked_texture_rows_height(TextureFormat::Rgba8Unorm, 0, 64), None);

    // Formats without a single block copy size are rejected.
    for fmt in [
        TextureFormat::Depth24Plus,
        TextureFormat::Depth24PlusStencil8,
        TextureFormat::Depth32FloatStencil8,
        TextureFormat::NV12,
        TextureFormat::P010,
    ] {
        assert_eq!(checked_texture_write_layout(fmt, 16, 16, 0, 0, 4, 4), None, "{fmt:?}");
        assert_eq!(checked_texture_rows_height(fmt, 16, 256), None, "{fmt:?}");
    }

    // Uncompressed RGBA8 layout matches tight row bytes and 256-byte padded row stride.
    assert_eq!(
        checked_texture_write_layout(TextureFormat::Rgba8Unorm, 32, 16, 2, 3, 13, 7),
        Some(TextureWriteLayout {
            row_bytes: 52,
            padded_bytes_per_row: COPY_BYTES_PER_ROW_ALIGNMENT,
            block_rows: 7,
            byte_len: 364,
            staged_size: 7 * u64::from(COPY_BYTES_PER_ROW_ALIGNMENT),
        }),
    );

    // BC1 (4x4 blocks, 8 bytes/block): block counts drive row bytes, block rows, and staging size.
    assert_eq!(
        checked_texture_write_layout(TextureFormat::Bc1RgbaUnorm, 16, 16, 4, 8, 8, 8),
        Some(TextureWriteLayout {
            row_bytes: 16,
            padded_bytes_per_row: COPY_BYTES_PER_ROW_ALIGNMENT,
            block_rows: 2,
            byte_len: 32,
            staged_size: 2 * u64::from(COPY_BYTES_PER_ROW_ALIGNMENT),
        }),
    );
    for (x, y, w, h) in [
        (2, 0, 8, 8),
        (0, 2, 8, 8),
        (0, 0, 6, 8),
        (0, 0, 8, 6),
        (12, 0, 8, 4),
        (0, 12, 4, 8),
        (u32::MAX - 3, 0, 4, 4),
        (0, u32::MAX - 3, 4, 4),
    ] {
        assert_eq!(
            checked_texture_write_layout(TextureFormat::Bc1RgbaUnorm, 16, 16, x, y, w, h),
            None,
            "BC1 ({x}, {y}, {w}, {h})",
        );
    }
    assert_eq!(checked_texture_rows_height(TextureFormat::Bc1RgbaUnorm, 8, 0), None);
    assert_eq!(checked_texture_rows_height(TextureFormat::Bc1RgbaUnorm, 8, 15), None);
    assert_eq!(checked_texture_rows_height(TextureFormat::Bc1RgbaUnorm, 8, 16), Some(4));
    assert_eq!(checked_texture_rows_height(TextureFormat::Bc1RgbaUnorm, 8, 40), Some(8));
    assert_eq!(checked_texture_rows_height(TextureFormat::Bc1RgbaUnorm, 6, 32), None);

    // Copy-row geometry rejects misaligned, zero-sized, out-of-bounds, and incompatible formats.
    let bc1 = TextureFormat::Bc1RgbaUnorm;
    for (src_fmt, dst_fmt, src_y, dst_y, w, h) in [
        (bc1, bc1, 0, 0, 8, 1),
        (bc1, bc1, 2, 0, 8, 4),
        (bc1, bc1, 0, 2, 8, 4),
        (bc1, bc1, 0, 0, 6, 4),
        (bc1, bc1, 0, 0, 0, 4),
        (bc1, bc1, 0, 0, 8, 0),
        (bc1, bc1, 0, 0, 12, 4),
        (bc1, bc1, 0, 0, 8, 12),
        (bc1, bc1, u32::MAX - 3, 0, 8, 4),
        (bc1, bc1, 0, u32::MAX - 3, 8, 4),
        (bc1, TextureFormat::Rgba8Unorm, 0, 0, 8, 4),
    ] {
        assert!(
            !checked_copy_texture_rows_geometry(src_fmt, dst_fmt, 8, 8, 8, 8, src_y, dst_y, w, h),
            "expected invalid copy geometry ({src_fmt:?} -> {dst_fmt:?}, {src_y}, {dst_y}, {w}, {h})",
        );
    }
    assert!(!checked_copy_texture_rows_geometry(bc1, bc1, 8, 4, 8, 8, 0, 0, 8, 8));
    assert!(!checked_copy_texture_rows_geometry(bc1, bc1, 8, 8, 8, 4, 0, 0, 8, 8));
    assert!(checked_copy_texture_rows_geometry(bc1, bc1, 8, 8, 8, 8, 0, 0, 8, 4));
    assert!(checked_copy_texture_rows_geometry(
        bc1,
        TextureFormat::Bc1RgbaUnormSrgb,
        8,
        8,
        8,
        8,
        0,
        4,
        8,
        4,
    ));

    // BC7 (4x4 blocks, 16 bytes/block) when row_bytes is already 256-byte aligned.
    assert_eq!(
        checked_texture_write_layout(TextureFormat::Bc7RgbaUnorm, 128, 8, 0, 0, 64, 8),
        Some(TextureWriteLayout {
            row_bytes: 256,
            padded_bytes_per_row: 256,
            block_rows: 2,
            byte_len: 512,
            staged_size: 512,
        }),
    );

    // Non-square ASTC 5x4 (16 bytes/block).
    let astc = TextureFormat::Astc { block: AstcBlock::B5x4, channel: AstcChannel::Unorm };
    assert_eq!(
        checked_texture_write_layout(astc, 20, 16, 5, 4, 10, 8),
        Some(TextureWriteLayout {
            row_bytes: 32,
            padded_bytes_per_row: COPY_BYTES_PER_ROW_ALIGNMENT,
            block_rows: 2,
            byte_len: 64,
            staged_size: 2 * u64::from(COPY_BYTES_PER_ROW_ALIGNMENT),
        }),
    );
    assert_eq!(checked_texture_write_layout(astc, 20, 16, 4, 4, 10, 8), None);
    assert_eq!(checked_texture_write_layout(astc, 20, 16, 5, 5, 10, 8), None);
    assert_eq!(checked_texture_write_layout(astc, 20, 16, 0, 0, 8, 8), None);
    assert_eq!(checked_texture_write_layout(astc, 20, 16, 0, 0, 10, 6), None);
    assert_eq!(checked_texture_rows_height(astc, 10, 64), Some(8));

    // Padded stride right at the largest u32 multiple of 256 succeeds; one texel wider overflows u32.
    let max_aligned_rgba_w =
        (u32::MAX / COPY_BYTES_PER_ROW_ALIGNMENT) * (COPY_BYTES_PER_ROW_ALIGNMENT / 4);
    assert_eq!(
        checked_texture_write_layout(
            TextureFormat::Rgba8Unorm,
            max_aligned_rgba_w,
            1,
            0,
            0,
            max_aligned_rgba_w,
            1,
        ),
        Some(TextureWriteLayout {
            row_bytes: 0xFFFF_FF00,
            padded_bytes_per_row: 0xFFFF_FF00,
            block_rows: 1,
            byte_len: 0xFFFF_FF00,
            staged_size: 0xFFFF_FF00,
        }),
    );
    let over_padded_w = max_aligned_rgba_w + 1;
    assert_eq!(
        checked_texture_write_layout(TextureFormat::Rgba8Unorm, over_padded_w, 1, 0, 0, over_padded_w, 1),
        None,
    );
    assert_eq!(
        checked_texture_write_layout(TextureFormat::R8Unorm, 0xFFFF_FF01, 1, 0, 0, 0xFFFF_FF01, 1),
        None,
    );
    let over_row_w = (u32::MAX / 4) + 1;
    assert_eq!(
        checked_texture_write_layout(TextureFormat::Rgba8Unorm, over_row_w, 1, 0, 0, over_row_w, 1),
        None,
    );

    #[cfg(target_pointer_width = "32")]
    assert_eq!(
        checked_texture_write_layout(
            TextureFormat::Rgba8Unorm,
            max_aligned_rgba_w,
            2,
            0,
            0,
            max_aligned_rgba_w,
            2,
        ),
        None,
    );
    #[cfg(target_pointer_width = "64")]
    assert_eq!(checked_texture_rows_height(TextureFormat::Bc1RgbaUnorm, 4, usize::MAX), None);
}

#[test]
fn try_copy_texture_rows_rejects_zero_and_oversized_rows() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let staging = Staging::new(&device, &queue);
    let make_copyable = |height: u32| {
        device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("try_copy_texture_rows bounds tex"),
            size: rune_gpu::Extent3d { width: 64, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: rune_gpu::TextureFormat::Rgba8Unorm,
            usage: rune_gpu::TextureUsages::COPY_DST | rune_gpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        })
    };
    let short = make_copyable(2);
    let tall = make_copyable(4);

    assert!(!staging.try_copy_texture_rows(&short, &tall, 0));
    assert!(!staging.try_copy_texture_rows(&short, &tall, 3));
    assert!(!staging.try_copy_texture_rows(&tall, &short, 3));
    assert!(!staging.try_copy_texture_rows(&short, &tall, u32::MAX));
    assert!(!staging.busy());
    assert!(staging.lock().pending.is_empty());
    assert_eq!(staging.stats().submits, 0);

    assert!(staging.try_copy_texture_rows(&short, &tall, 2));
    assert!(staging.busy());
    {
        let s = staging.lock();
        assert_eq!(s.pending.len(), 1);
        assert!(matches!(&s.pending[0], Pending::CopyTexture { width: 64, height: 2, .. }));
    }
    crate::tests::flush_and_wait(&device, &queue, &staging);
}