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