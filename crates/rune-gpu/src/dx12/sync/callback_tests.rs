//! WARP integration tests for DX12 callback draining on [`super::Dx12Queue::submit`].

#![cfg(not(feature = "test-gpu-noop"))]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::dx12::{BufferMapState, Dx12Device, Dx12Instance, Dx12Queue};
use crate::types::{
    BufferDescriptor, BufferUsages, CommandEncoderDescriptor, DeviceDescriptor, InstanceFlags,
    MapMode, PollStatus, PollType, RequestAdapterOptions, SubmissionIndex,
};

use super::{PendingMapCallback, PendingMapKind, PendingWorkCallback};

fn open_warp_device() -> (Dx12Instance, Dx12Device, Dx12Queue) {
    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapter = instance
        .request_adapter(&RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        })
        .expect("select WARP adapter");
    let (device, queue) = adapter
        .request_device(&DeviceDescriptor {
            label: Some("dx12_callback_test"),
            ..Default::default()
        })
        .expect("create WARP D3D12 device");
    (instance, device, queue)
}

#[test]
fn submit_drains_ready_callbacks_outside_locks_and_skips_locks_when_empty() {
    let _pool_guard = super::pool_tests::lock_warp_pool_tests();
    let (_instance, device, queue) = open_warp_device();
    let sync = &queue.sync;

    // With no pending callbacks, draining must skip `reap_lock` and both callback mutexes.
    assert!(!sync.has_pending_callbacks());
    {
        let _reap = sync.reap_lock.lock().unwrap();
        let _work = sync.work_callbacks.lock().unwrap();
        let _map = sync.map_callbacks.lock().unwrap();
        assert!(!sync.try_drain_completed_callbacks());
    }

    let enc = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("create encoder");
    let done_serial = queue
        .submit([enc.finish().expect("finish encoder")])
        .expect("submit")
        .index;
    assert!(
        sync.fence
            .wait(&sync.device, done_serial, None)
            .expect("wait fence")
    );
    let future_serial = done_serial + 100;

    let log = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let sync_map = Arc::clone(sync);
    let log_map = Arc::clone(&log);
    let reentrant_queue = queue.clone();
    sync.push_map_callback(PendingMapCallback {
        submission: done_serial,
        kind: PendingMapKind::Callback(Box::new(move |res| {
            assert!(res.is_ok());
            assert!(sync_map.submit_lock.try_lock().is_ok());
            assert!(sync_map.reap_lock.try_lock().is_ok());
            assert!(sync_map.work_callbacks.try_lock().is_ok());
            assert!(sync_map.map_callbacks.try_lock().is_ok());
            log_map.lock().unwrap().push("map");
            reentrant_queue
                .submit(std::iter::empty())
                .expect("reentrant submit inside map callback");
        })),
    });

    let sync_work = Arc::clone(sync);
    let log_work = Arc::clone(&log);
    sync.push_work_callback(PendingWorkCallback {
        submission: done_serial,
        callback: Box::new(move || {
            assert!(sync_work.submit_lock.try_lock().is_ok());
            assert!(sync_work.reap_lock.try_lock().is_ok());
            assert!(sync_work.work_callbacks.try_lock().is_ok());
            assert!(sync_work.map_callbacks.try_lock().is_ok());
            log_work.lock().unwrap().push("work");
        }),
    });

    let log_future_map = Arc::clone(&log);
    sync.push_map_callback(PendingMapCallback {
        submission: future_serial,
        kind: PendingMapKind::Callback(Box::new(move |res| {
            assert!(res.is_ok());
            log_future_map.lock().unwrap().push("future_map");
        })),
    });

    let log_future_work = Arc::clone(&log);
    sync.push_work_callback(PendingWorkCallback {
        submission: future_serial,
        callback: Box::new(move || {
            log_future_work.lock().unwrap().push("future_work");
        }),
    });

    assert!(sync.has_pending_callbacks());
    queue
        .submit(std::iter::empty())
        .expect("empty submit drains completed callbacks");
    assert_eq!(*log.lock().unwrap(), vec!["map", "work"]);
    assert!(sync.has_pending_callbacks());
    assert_eq!(sync.map_callbacks.lock().unwrap().len(), 1);
    assert_eq!(sync.work_callbacks.lock().unwrap().len(), 1);

    sync.reap_and_run_callbacks(future_serial - 1);
    assert_eq!(*log.lock().unwrap(), vec!["map", "work"]);
    sync.reap_and_run_callbacks(future_serial);
    assert_eq!(
        *log.lock().unwrap(),
        vec!["map", "work", "future_map", "future_work"]
    );
    assert!(!sync.has_pending_callbacks());
    assert!(sync.map_callbacks.lock().unwrap().is_empty());
    assert!(sync.work_callbacks.lock().unwrap().is_empty());
}

#[test]
fn submit_completes_deferred_map_and_drains_before_validation_error() {
    let (_instance, device, queue) = open_warp_device();
    let buf = device
        .create_buffer(&BufferDescriptor {
            label: Some("dx12_staging_chunk"),
            size: 64,
            usage: BufferUsages::MAP_WRITE | BufferUsages::COPY_SRC,
            mapped_at_creation: true,
        })
        .expect("create staging buffer");
    let dst = device
        .create_buffer(&BufferDescriptor {
            label: Some("dx12_staging_dst"),
            size: 64,
            usage: BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
        .expect("create dst buffer");
    buf.unmap().expect("unmap staging buffer");

    let mapped_ok = Arc::new(AtomicBool::new(false));
    let mapped_cb = Arc::clone(&mapped_ok);
    let mut enc = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("create encoder");
    enc.copy_buffer_to_buffer(&buf, 0, &dst, 0, 64)
        .expect("record copy");
    enc.map_buffer_on_submit(&buf, MapMode::Write, 0..64, move |res| {
        mapped_cb.store(res.is_ok(), Ordering::Release);
    });
    let serial = queue
        .submit([enc.finish().expect("finish encoder")])
        .expect("submit")
        .index;
    assert!(
        queue
            .sync
            .fence
            .wait(&queue.sync.device, serial, None)
            .expect("wait fence")
    );

    // Follow-up submit must complete the deferred map without calling `Dx12Device::poll`.
    queue
        .submit(std::iter::empty())
        .expect("follow-up submit drains map callback");
    assert!(mapped_ok.load(Ordering::Acquire));
    assert!(matches!(buf.map_state(), BufferMapState::Mapped { .. }));

    // Rejected submits still drain prior completed callbacks after releasing `submit_lock`.
    let err_drained = Arc::new(AtomicBool::new(false));
    let err_drained_cb = Arc::clone(&err_drained);
    queue.sync.push_work_callback(PendingWorkCallback {
        submission: serial,
        callback: Box::new(move || err_drained_cb.store(true, Ordering::Release)),
    });
    let mut bad_enc = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("create bad encoder");
    bad_enc
        .copy_buffer_to_buffer(&buf, 0, &dst, 0, 64)
        .expect("record mapped-buffer copy");
    assert!(
        queue
            .submit([bad_enc.finish().expect("finish bad encoder")])
            .is_err()
    );
    assert!(err_drained.load(Ordering::Acquire));

    buf.unmap().expect("unmap remapped buffer");
}

#[test]
fn published_serial_gates_concurrent_callback_dispatch() {
    let (_instance, device, queue) = open_warp_device();
    let sync = &queue.sync;

    let enc1 = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("create encoder 1");
    let s1 = queue
        .submit([enc1.finish().expect("finish encoder 1")])
        .expect("submit 1")
        .index;
    let enc2 = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("create encoder 2");
    let s2 = queue
        .submit([enc2.finish().expect("finish encoder 2")])
        .expect("submit 2")
        .index;
    assert!(sync.fence.wait(&sync.device, s2, None).expect("wait fence"));

    // Simulate a concurrent submit whose fence reached `s2` before `s2` published its callbacks.
    sync.published_serial.store(s1, Ordering::Release);
    let log = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let log_w1 = Arc::clone(&log);
    sync.push_work_callback(PendingWorkCallback {
        submission: s1,
        callback: Box::new(move || log_w1.lock().unwrap().push("w1")),
    });
    let log_w2 = Arc::clone(&log);
    sync.push_work_callback(PendingWorkCallback {
        submission: s2,
        callback: Box::new(move || log_w2.lock().unwrap().push("w2")),
    });
    let log_m2 = Arc::clone(&log);
    sync.push_map_callback(PendingMapCallback {
        submission: s2,
        kind: PendingMapKind::Callback(Box::new(move |res| {
            assert!(res.is_ok());
            log_m2.lock().unwrap().push("m2");
        })),
    });

    assert!(sync.try_drain_completed_callbacks());
    assert_eq!(*log.lock().unwrap(), vec!["w1"]);
    device.poll(PollType::Poll).expect("poll while unpublished");
    assert_eq!(*log.lock().unwrap(), vec!["w1"]);

    // Once `s2` is published, draining runs `m2` before `w2` even though `w2` was pushed first.
    sync.published_serial.fetch_max(s2, Ordering::AcqRel);
    queue
        .submit(std::iter::empty())
        .expect("submit after publish");
    assert_eq!(*log.lock().unwrap(), vec!["w1", "m2", "w2"]);
    assert!(!sync.has_pending_callbacks());
}

#[test]
fn panic_in_callback_requeues_remaining_callbacks_without_stranding() {
    let (_instance, device, queue) = open_warp_device();
    let sync = &queue.sync;

    let enc1 = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("create encoder 1");
    let s1 = queue
        .submit([enc1.finish().expect("finish encoder 1")])
        .expect("submit 1")
        .index;
    let enc2 = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("create encoder 2");
    let s2 = queue
        .submit([enc2.finish().expect("finish encoder 2")])
        .expect("submit 2")
        .index;
    assert!(sync.fence.wait(&sync.device, s2, None).expect("wait fence"));

    sync.push_map_callback(PendingMapCallback {
        submission: s1,
        kind: PendingMapKind::Callback(Box::new(|_| panic!("boom in first map callback"))),
    });
    let log = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let log_m2 = Arc::clone(&log);
    sync.push_map_callback(PendingMapCallback {
        submission: s2,
        kind: PendingMapKind::Callback(Box::new(move |res| {
            assert!(res.is_ok());
            log_m2.lock().unwrap().push("m2");
        })),
    });
    let log_w2 = Arc::clone(&log);
    sync.push_work_callback(PendingWorkCallback {
        submission: s2,
        callback: Box::new(move || log_w2.lock().unwrap().push("w2")),
    });

    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        queue.submit(std::iter::empty()).expect("submit");
    }));
    assert!(caught.is_err());
    assert!(sync.has_pending_callbacks());
    assert!(log.lock().unwrap().is_empty());

    // A subsequent drain completes the re-queued callbacks in order without stranding them.
    queue
        .submit(std::iter::empty())
        .expect("recovery submit drains requeued callbacks");
    assert_eq!(*log.lock().unwrap(), vec!["m2", "w2"]);
    assert!(!sync.has_pending_callbacks());
    assert!(sync.map_callbacks.lock().unwrap().is_empty());
    assert!(sync.work_callbacks.lock().unwrap().is_empty());
}

#[test]
fn on_submitted_work_done_respects_pending_maps_and_active_retire_guards() {
    let (_instance, device, queue) = open_warp_device();
    let sync = &queue.sync;

    let enc = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("create encoder");
    let serial = queue
        .submit([enc.finish().expect("finish encoder")])
        .expect("submit")
        .index;
    assert!(
        sync.fence
            .wait(&sync.device, serial, None)
            .expect("wait fence")
    );

    // A queued map callback for `serial` must run before `on_submitted_work_done`.
    let log = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let log_map = Arc::clone(&log);
    sync.push_map_callback(PendingMapCallback {
        submission: serial,
        kind: PendingMapKind::Callback(Box::new(move |res| {
            assert!(res.is_ok());
            log_map.lock().unwrap().push("map");
        })),
    });
    let log_work = Arc::clone(&log);
    queue.on_submitted_work_done(move || log_work.lock().unwrap().push("work"));
    assert_eq!(*log.lock().unwrap(), vec!["map", "work"]);

    // While a retire guard is active for `serial`, `on_submitted_work_done` must queue instead of
    // running inline ahead of the currently executing callback batch.
    let active_guard = sync.callback_retires.begin(serial);
    let log2 = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let log2_cb = Arc::clone(&log2);
    queue.on_submitted_work_done(move || log2_cb.lock().unwrap().push("work_after_active"));
    assert!(log2.lock().unwrap().is_empty());
    drop(active_guard);

    queue
        .submit(std::iter::empty())
        .expect("submit drains queued work-done callback");
    assert_eq!(*log2.lock().unwrap(), vec!["work_after_active"]);
    assert!(!sync.has_pending_callbacks());
}

#[test]
fn recursive_drain_inside_map1_runs_work_after_map2_without_reentrant_poll_spin() {
    let (_instance, device, queue) = open_warp_device();
    let sync = &queue.sync;

    let enc1 = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("create encoder 1");
    let s1 = queue
        .submit([enc1.finish().expect("finish encoder 1")])
        .expect("submit 1")
        .index;
    let enc2 = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("create encoder 2");
    let s2 = queue
        .submit([enc2.finish().expect("finish encoder 2")])
        .expect("submit 2")
        .index;
    assert!(sync.fence.wait(&sync.device, s2, None).expect("wait fence"));

    let log = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let log_m1 = Arc::clone(&log);
    let log_w = Arc::clone(&log);
    let q_m1 = queue.clone();
    let sync_m1 = Arc::clone(sync);
    sync.push_map_callback(PendingMapCallback {
        submission: s1,
        kind: PendingMapKind::Callback(Box::new(move |res| {
            assert!(res.is_ok());
            log_m1.lock().unwrap().push("map1");
            q_m1.on_submitted_work_done(move || log_w.lock().unwrap().push("work"));
            // Recursive drain while this batch is active must NOT dispatch `work` ahead of `map2`.
            sync_m1.try_drain_completed_callbacks();
            assert_eq!(*log_m1.lock().unwrap(), vec!["map1"]);
        })),
    });

    let log_m2 = Arc::clone(&log);
    let dev_m2 = device.clone();
    sync.push_map_callback(PendingMapCallback {
        submission: s2,
        kind: PendingMapKind::Callback(Box::new(move |res| {
            assert!(res.is_ok());
            // Reentrant Wait on the active dispatcher thread must exit immediately (not spin)
            // while `work` remains queued for the post-batch follow-up drain.
            let status = dev_m2
                .poll(PollType::Wait {
                    submission_index: Some(SubmissionIndex::new(s2)),
                    timeout: Some(std::time::Duration::from_secs(2)),
                })
                .expect("reentrant poll must not time out");
            assert_eq!(status, PollStatus::WaitSucceeded);
            log_m2.lock().unwrap().push("map2");
        })),
    });

    assert!(sync.try_drain_completed_callbacks());
    assert_eq!(*log.lock().unwrap(), vec!["map1", "map2", "work"]);
    assert!(!sync.has_pending_callbacks());
    assert!(!sync.has_pending_or_active_callbacks_le(s2));
}
