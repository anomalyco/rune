//! WARP integration tests for DX12 submit-time shared preamble command list merging and rollback.

#![cfg(not(feature = "test-gpu-noop"))]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::dx12::command::{
    Dx12RenderPassColorAttachment, Dx12RenderPassDescriptor, LazyInitShadow,
};
use crate::dx12::{Dx12Buffer, Dx12Device};
use crate::types::{
    BufferDescriptor, BufferUsages, Color, CommandEncoderDescriptor, Extent3d, LoadOp, MapMode,
    Operations, PollType, StoreOp, TextureDescriptor, TextureDimension, TextureFormat,
    TextureUsages, TextureViewDescriptor,
};
use crate::win_com::d3d12::{
    D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE,
    D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER,
};

use super::pool_tests::{lock_warp_pool_tests, open_warp_device};
use super::{PendingPreamble, build_state_preamble};

fn readback(device: &Dx12Device, buf: &Dx12Buffer, len: usize) -> Vec<u8> {
    let done = Arc::new(AtomicBool::new(false));
    let done_cb = Arc::clone(&done);
    buf.map_async(MapMode::Read, 0..len as u64, move |res| {
        assert!(res.is_ok(), "readback map_async failed");
        done_cb.store(true, Ordering::Release);
    });
    device
        .poll(PollType::wait_indefinitely())
        .expect("poll readback");
    assert!(done.load(Ordering::Acquire), "map_async callback must fire");
    let out = buf
        .get_mapped_range(0..len as u64)
        .expect("get_mapped_range")
        .to_vec();
    buf.unmap().expect("unmap readback");
    out
}

fn make_buffer(device: &Dx12Device, label: &str, usage: BufferUsages) -> Dx12Buffer {
    device
        .create_buffer(&BufferDescriptor {
            label: Some(label),
            size: 64,
            usage,
            mapped_at_creation: false,
        })
        .expect("create buffer")
}

#[test]
fn submit_merges_upload_and_state_preamble_into_one_list_and_skips_when_empty() {
    let _guard = lock_warp_pool_tests();
    let (_instance, device, queue) = open_warp_device();
    let total_lists = || {
        let (_, created, reset) = queue.sync.cmd_pool.test_counters();
        created + reset
    };

    let src = make_buffer(
        &device,
        "preamble_src",
        BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
    );
    let rb = make_buffer(
        &device,
        "preamble_rb",
        BufferUsages::COPY_DST | BufferUsages::MAP_READ,
    );
    let tex = device
        .create_texture(&TextureDescriptor {
            label: Some("preamble_rt"),
            size: Extent3d {
                width: 4,
                height: 4,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::RENDER_ATTACHMENT
                | TextureUsages::COPY_DST
                | TextureUsages::COPY_SRC,
            view_formats: &[] as &[TextureFormat],
        })
        .expect("create texture");
    let view = tex
        .create_view(&TextureViewDescriptor::default())
        .expect("create view");
    let load_pass = Dx12RenderPassDescriptor {
        label: None,
        color_attachments: &[Some(Dx12RenderPassColorAttachment {
            view: &view,
            resolve_target: None,
            ops: Operations {
                load: LoadOp::Load,
                store: StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
    };
    let clear_pass = Dx12RenderPassDescriptor {
        label: None,
        color_attachments: &[Some(Dx12RenderPassColorAttachment {
            view: &view,
            resolve_target: None,
            ops: Operations {
                load: LoadOp::Clear(Color::BLUE),
                store: StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
    };

    // 1. Staged upload + lazy-init clear + state transitions merge into 1 preamble (2 lists total).
    queue
        .write_buffer(&src, 0, &[0xAB; 64])
        .expect("stage upload 1");
    let mut enc = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("enc 1");
    enc.copy_buffer_to_buffer(&src, 0, &rb, 0, 64)
        .expect("copy 1");
    drop(enc.begin_render_pass(&load_pass).expect("load pass"));
    enc.transition_for_present(&tex);
    let cb = enc.finish().expect("finish 1");
    let before = total_lists();
    queue.submit([cb]).expect("submit 1");
    assert_eq!(
        total_lists() - before,
        1,
        "upload, lazy-init, and state transitions must share 1 preamble list"
    );
    assert_eq!(
        queue.sync.last_exec_list_count_for_test(),
        2,
        "expected [preamble, main] = 2 submitted command lists"
    );
    assert_eq!(src.committed_state(), D3D12_RESOURCE_STATE_COPY_SOURCE);
    assert_eq!(
        tex.committed_subresource_state(0),
        D3D12_RESOURCE_STATE_PRESENT
    );
    device.poll(PollType::wait_indefinitely()).expect("poll 1");
    assert_eq!(readback(&device, &rb, 64), vec![0xAB; 64]);

    // 2. Steady-state upload + state transition (no lazy-init) emits 1 preamble and reuses pool.
    let (alloc_warm, list_warm, _) = queue.sync.cmd_pool.test_counters();
    queue
        .write_buffer(&src, 0, &[0xCD; 64])
        .expect("stage upload 2");
    let mut enc = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("enc 2");
    enc.copy_buffer_to_buffer(&src, 0, &rb, 0, 64)
        .expect("copy 2");
    drop(enc.begin_render_pass(&clear_pass).expect("clear pass 2"));
    enc.transition_for_present(&tex);
    let cb = enc.finish().expect("finish 2");
    let before = total_lists();
    queue.submit([cb]).expect("submit 2");
    assert_eq!(
        total_lists() - before,
        1,
        "upload and state transitions must share 1 preamble list"
    );
    assert_eq!(queue.sync.last_exec_list_count_for_test(), 2);
    let (alloc_after, list_after, _) = queue.sync.cmd_pool.test_counters();
    assert_eq!((alloc_after, list_after), (alloc_warm, list_warm));
    device.poll(PollType::wait_indefinitely()).expect("poll 2");
    assert_eq!(readback(&device, &rb, 64), vec![0xCD; 64]);

    // 3. Zero uploads with matching predicted state emits 0 preamble lists (1 list total).
    let mut enc = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("enc 3");
    enc.copy_buffer_to_buffer(&src, 0, &rb, 0, 64)
        .expect("copy 3");
    drop(enc.begin_render_pass(&clear_pass).expect("clear pass 3"));
    enc.transition_for_present(&tex);
    let cb = enc.finish().expect("finish 3");
    let before = total_lists();
    queue.submit([cb]).expect("submit 3");
    assert_eq!(
        total_lists() - before,
        0,
        "submit with neither uploads nor state mismatches must skip preamble"
    );
    assert_eq!(queue.sync.last_exec_list_count_for_test(), 1);
    device.poll(PollType::wait_indefinitely()).expect("poll 3");

    // 4. Empty submit with no uploads emits 0 lists.
    let before = total_lists();
    queue.submit([]).expect("submit empty");
    assert_eq!(total_lists() - before, 0);
    assert_eq!(queue.sync.last_exec_list_count_for_test(), 0);

    // 5. Empty command buffer ahead of a non-empty buffer still merges upload + state into 1 list.
    queue
        .write_buffer(&src, 0, &[0xEF; 64])
        .expect("stage upload 5");
    let empty_cb = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("empty enc")
        .finish()
        .expect("empty finish");
    assert!(empty_cb.list.is_none());
    let mut enc = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("enc 5");
    enc.copy_buffer_to_buffer(&src, 0, &rb, 0, 64)
        .expect("copy 5");
    let cb = enc.finish().expect("finish 5");
    let before = total_lists();
    queue.submit([empty_cb, cb]).expect("submit 5");
    assert_eq!(total_lists() - before, 1);
    assert_eq!(queue.sync.last_exec_list_count_for_test(), 2);
    device.poll(PollType::wait_indefinitely()).expect("poll 5");
    assert_eq!(readback(&device, &rb, 64), vec![0xEF; 64]);
}

#[test]
fn submit_flushes_separate_preambles_between_non_empty_buffers() {
    let _guard = lock_warp_pool_tests();
    let (_instance, device, queue) = open_warp_device();
    let total_lists = || {
        let (_, created, reset) = queue.sync.cmd_pool.test_counters();
        created + reset
    };

    let src = make_buffer(
        &device,
        "multi_src",
        BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
    );
    let mid = make_buffer(
        &device,
        "multi_mid",
        BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
    );
    let rb = make_buffer(
        &device,
        "multi_rb",
        BufferUsages::COPY_DST | BufferUsages::MAP_READ,
    );

    queue
        .write_buffer(&src, 0, &[0x33; 64])
        .expect("stage multi");
    let mut enc0 = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("enc0");
    enc0.copy_buffer_to_buffer(&src, 0, &mid, 0, 64)
        .expect("copy 0");
    let cb0 = enc0.finish().expect("finish 0");

    let mut enc1 = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("enc1");
    enc1.copy_buffer_to_buffer(&mid, 0, &rb, 0, 64)
        .expect("copy 1");
    let cb1 = enc1.finish().expect("finish 1");

    // Expect [upload+state0, cb0, state1, cb1] = 2 preamble lists, 4 total submitted.
    let before = total_lists();
    queue.submit([cb0, cb1]).expect("submit multi");
    assert_eq!(total_lists() - before, 2);
    assert_eq!(queue.sync.last_exec_list_count_for_test(), 4);
    assert_eq!(readback(&device, &rb, 64), vec![0x33; 64]);
}

#[test]
fn shared_preamble_rolls_back_state_uploads_and_pool_handles_on_error() {
    let _guard = lock_warp_pool_tests();
    let (_instance, device, queue) = open_warp_device();
    let total_lists = || {
        let (_, created, reset) = queue.sync.cmd_pool.test_counters();
        created + reset
    };

    let src = make_buffer(
        &device,
        "rb_src",
        BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
    );
    let other = make_buffer(
        &device,
        "rb_other",
        BufferUsages::VERTEX | BufferUsages::COPY_DST,
    );
    let rb = make_buffer(
        &device,
        "rb_dst",
        BufferUsages::COPY_DST | BufferUsages::MAP_READ,
    );

    // Warm up the pool with 2 pairs (preamble + main) and leave `src` in `COPY_SOURCE`.
    queue
        .write_buffer(&src, 0, &[0x11; 64])
        .expect("stage warmup");
    let mut warm = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("warm enc");
    warm.copy_buffer_to_buffer(&src, 0, &rb, 0, 64)
        .expect("warm copy");
    queue
        .submit([warm.finish().expect("warm finish")])
        .expect("warm submit");
    device
        .poll(PollType::wait_indefinitely())
        .expect("warm poll");
    assert_eq!(src.committed_state(), D3D12_RESOURCE_STATE_COPY_SOURCE);
    assert_eq!(other.committed_state(), D3D12_RESOURCE_STATE_COMMON);

    queue
        .write_buffer(&src, 0, &[0x77; 64])
        .expect("stage rollback");
    let mut enc = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("enc");
    enc.copy_buffer_to_buffer(&src, 0, &rb, 0, 64)
        .expect("copy");
    enc.queue_buffer_transition(&other, D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER);
    let cb = enc.finish().expect("finish");

    let pool_before = queue.sync.cmd_pool.pool_lens();
    let scratch_before = queue.sync.cmd_pool.scratch_pool_len();
    assert!(pool_before.0 >= 1 && pool_before.1 >= 1 && scratch_before >= 1);

    // Dropping an uncommitted shared preamble, upload guard, and shadow restores all three.
    {
        let mut shadow_owner = LazyInitShadow::default();
        let mut shadow = shadow_owner.begin();
        let mut preamble = PendingPreamble::new(&queue.sync);
        let guard = queue
            .sync
            .upload_ring
            .flush_staged_copies(&queue.sync, &mut preamble, &mut shadow)
            .expect("flush")
            .expect("staged guard");
        assert!(preamble.open.is_some());
        assert_eq!(src.committed_state(), D3D12_RESOURCE_STATE_COPY_DEST);
        assert_eq!(
            queue.sync.cmd_pool.pool_lens(),
            (pool_before.0 - 1, pool_before.1 - 1)
        );
        let before_state = total_lists();
        build_state_preamble(&cb, &mut preamble, &mut shadow).expect("state preamble");
        assert_eq!(
            total_lists() - before_state,
            0,
            "state preamble must reuse open upload preamble"
        );
        assert_eq!(
            other.committed_state(),
            D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER
        );
        drop((preamble, guard, shadow));
    }
    assert_eq!(queue.sync.cmd_pool.pool_lens(), pool_before);
    assert_eq!(queue.sync.cmd_pool.scratch_pool_len(), scratch_before);
    assert_eq!(src.committed_state(), D3D12_RESOURCE_STATE_COPY_SOURCE);
    assert_eq!(other.committed_state(), D3D12_RESOURCE_STATE_COMMON);
    assert!(queue.sync.upload_ring.has_staged());

    // Subsequent submit replays the requeued upload and transitions cleanly.
    queue.submit([cb]).expect("submit after rollback");
    assert_eq!(queue.sync.last_exec_list_count_for_test(), 2);
    assert!(!queue.sync.upload_ring.has_staged());
    assert_eq!(
        other.committed_state(),
        D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER
    );
    assert_eq!(readback(&device, &rb, 64), vec![0x77; 64]);

    // Mapped-buffer rejection leaves staged uploads and resource state intact with 0 lists opened.
    let mapped = Arc::new(AtomicBool::new(false));
    let mapped_cb = Arc::clone(&mapped);
    rb.map_async(MapMode::Read, 0..64, move |res| {
        assert!(res.is_ok(), "map_async failed");
        mapped_cb.store(true, Ordering::Release);
    });
    device
        .poll(PollType::wait_indefinitely())
        .expect("poll map");
    assert!(mapped.load(Ordering::Acquire));

    queue
        .write_buffer(&src, 0, &[0x99; 64])
        .expect("stage for reject");
    let mut enc_err = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("enc err");
    enc_err
        .copy_buffer_to_buffer(&src, 0, &rb, 0, 64)
        .expect("copy err");
    let cb_err = enc_err.finish().expect("finish err");
    let before_err = total_lists();
    assert!(
        queue.submit([cb_err]).is_err(),
        "mapped buffer must reject submit"
    );
    assert_eq!(total_lists() - before_err, 0);
    assert!(queue.sync.upload_ring.has_staged());
    assert_eq!(src.committed_state(), D3D12_RESOURCE_STATE_COPY_SOURCE);
    rb.unmap().expect("unmap rb");

    // Simulated device loss (without calling `RemoveDevice`) rejects opening a preamble and
    // preserves the staged upload without mutating state.
    queue.sync.removed.store(true, Ordering::Release);
    let mut shadow_owner = LazyInitShadow::default();
    let mut shadow = shadow_owner.begin();
    let mut preamble = PendingPreamble::new(&queue.sync);
    let err = queue
        .sync
        .upload_ring
        .flush_staged_copies(&queue.sync, &mut preamble, &mut shadow)
        .err()
        .expect("removed device must fail opening preamble");
    assert!(err.is_device_lost(), "expected DeviceLost, got {err:?}");
    assert!(preamble.open.is_none());
    assert!(queue.sync.upload_ring.has_staged());
    assert_eq!(src.committed_state(), D3D12_RESOURCE_STATE_COPY_SOURCE);
    drop((preamble, shadow));
    device.destroy();
}
