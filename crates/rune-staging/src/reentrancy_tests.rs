//! Verifies that `Staging` releases `StagingShared::inner` before `Queue::submit` (including on
//! `MAX_PENDING` auto-submit) and preserves strict FIFO ordering across reentrant callbacks.
//!
//! Contract: if a callback executing inside `Staging`'s `Queue::submit` call writes to the same
//! `Staging` and calls `Staging::submit()`, the new batch is appended to the FIFO `submit_queue`
//! and submitted by the outer drain loop immediately after the active `Queue::submit` returns
//! (before the outer `Staging::submit()` / auto-submitting write returns to its caller).

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use crate::{MAX_PENDING, Staging};

fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(out) = future.as_mut().poll(&mut cx) {
            return out;
        }
        std::thread::yield_now();
    }
}

fn gpu_with_backend() -> Option<(rune_gpu::Device, rune_gpu::Queue, rune_gpu::Backend)> {
    crate::set_direct(|_, _, _| false);
    let mut desc = rune_gpu::InstanceDescriptor::new_without_display_handle();
    desc.backend_options.noop.enable = true;
    let instance = rune_gpu::Instance::new(desc);
    let adapter =
        match block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default())) {
            Ok(adapter) => adapter,
            Err(error) => {
                if std::env::var_os("RUNE_ALLOW_NO_GPU")
                    .is_some_and(|v| matches!(v.to_str(), Some("1" | "true" | "TRUE" | "yes")))
                {
                    return None;
                }
                panic!("a wgpu adapter: {error}");
            }
        };
    let backend = adapter.get_info().backend;
    let (device, queue) = block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))
        .expect("a wgpu device");
    Some((device, queue, backend))
}

#[test]
fn auto_submit_and_reentrant_submit_preserve_fifo_order_without_deadlock() {
    let Some((device, queue, backend)) = gpu_with_backend() else {
        return;
    };
    let drains_on_submit = matches!(backend, rune_gpu::Backend::Dx12 | rune_gpu::Backend::Metal);
    let staging = Staging::new(&device, &queue);

    let half_plus = (MAX_PENDING / 2 + (1 << 20)) as usize; // 9 MiB: two writes exceed 16 MiB.
    let big_chunk = vec![0xAAu8; half_plus];
    let big_dst = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("reentrant staging big dst"),
        size: half_plus as u64,
        usage: rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let order_dst = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("reentrant staging order dst"),
        size: 8,
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });

    // Stage stale 0x11 plus 9 MiB (still <= MAX_PENDING).
    staging.write_buffer(&order_dst, 0, &[0x11u8; 8]);
    staging.write_buffer(&big_dst, 0, &big_chunk);

    // Arm a work-done callback that re-enters `staging` with stats, a newer 0x22 write, submit,
    // and trim while the outer submit/auto-submit is running.
    let ran = Arc::new(AtomicBool::new(false));
    let ran_cb = Arc::clone(&ran);
    let st_cb = staging.clone();
    let order_cb = order_dst.clone();
    let enc = device.create_command_encoder(&Default::default());
    enc.on_submitted_work_done(move || {
        assert!(st_cb.stats().writes >= 2);
        st_cb.write_buffer(&order_cb, 0, &[0x22u8; 8]);
        st_cb.submit();
        st_cb.trim();
        ran_cb.store(true, Ordering::Release);
    });
    queue.submit([enc.finish()]);

    if drains_on_submit && !ran.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(25));
    }

    // Trigger a real MAX_PENDING auto-submit (writing another 9 MiB; if `enc`'s callback already
    // flushed the first 9 MiB during `queue.submit`, write twice so auto-submit is still exercised).
    let submits_before = staging.stats().submits;
    staging.write_buffer(&big_dst, 0, &big_chunk);
    if staging.stats().submits == submits_before {
        staging.write_buffer(&big_dst, 0, &big_chunk);
    }
    assert!(
        staging.stats().submits > submits_before,
        "writing > MAX_PENDING must trigger automatic submission",
    );

    if drains_on_submit {
        // On DX12/Metal, the callback must fire via `Staging::submit()` without `Device::poll`.
        for _ in 0..200 {
            if ran.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
            staging.write_buffer(&big_dst, 0, &[0xCCu8; 8]);
            staging.submit();
        }
        assert!(
            ran.load(Ordering::Acquire),
            "callback must fire during Staging submit before any Device::poll on {backend:?}",
        );
    }

    // Flush the trailing 9 MiB write (targets `big_dst`, never `order_dst`).
    staging.submit();
    if !drains_on_submit {
        device
            .poll(rune_gpu::PollType::wait_indefinitely())
            .expect("drain callback on backend without submit-time draining");
        staging.submit();
    }
    assert!(ran.load(Ordering::Acquire));

    // Read back `order_dst`: the callback's 0x22 write must land after the earlier 0x11 batch.
    let readback = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("reentrant staging readback"),
        size: 8,
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut copy_enc = device.create_command_encoder(&Default::default());
    copy_enc.copy_buffer_to_buffer(&order_dst, 0, &readback, 0, 8);
    queue.submit([copy_enc.finish()]);
    let slice = readback.slice(..);
    slice.map_async(rune_gpu::MapMode::Read, |_| {});
    device
        .poll(rune_gpu::PollType::wait_indefinitely())
        .expect("readback poll");
    let got = slice.get_mapped_range().expect("mapped readback");
    assert_eq!(
        &got[..8],
        &[0x22u8; 8],
        "reentrant staging write must not be overwritten backwards by stale earlier batch",
    );
}
