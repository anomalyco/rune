use super::*;

#[test]
fn buffer_map_state_machine_enforces_generation_matching() {
    let mut st = BufferMapState::Unmapped;
    assert_eq!(
        st.step(BufferMapEvent::RequestMap {
            mode: types::MapMode::Read,
            range: 0..64,
            submission: 3,
            generation: 1,
        }),
        BufferMapEffect::AwaitSubmission {
            submission: 3,
            generation: 1,
        }
    );
    // Cancel first map, then start a second map (generation 2).
    assert_eq!(st.step(BufferMapEvent::Unmap), BufferMapEffect::CompleteErr);
    assert_eq!(
        st.step(BufferMapEvent::RequestMap {
            mode: types::MapMode::Read,
            range: 0..64,
            submission: 4,
            generation: 2,
        }),
        BufferMapEffect::AwaitSubmission {
            submission: 4,
            generation: 2,
        }
    );
    // Stale generation-1 completion MUST be ignored and leave generation-2 pending!
    assert_eq!(
        st.step(BufferMapEvent::GpuComplete { generation: 1 }),
        BufferMapEffect::IgnoreStale
    );
    assert!(matches!(st, BufferMapState::PendingMap { generation: 2, .. }));
    // Matching generation-2 completion transitions to Mapped.
    assert_eq!(
        st.step(BufferMapEvent::GpuComplete { generation: 2 }),
        BufferMapEffect::CompleteOk
    );
    assert!(matches!(st, BufferMapState::Mapped { .. }));
}

#[test]
fn unmap_and_destroy_immediately_cancel_pending_map_and_block_remapping() {
    let map_state = Mutex::new(BufferMapState::Unmapped);
    let pending_cb: PendingMapSlot = Arc::new(Mutex::new(None));
    let results = Arc::new(Mutex::new(Vec::<(u64, bool)>::new()));
    let make_cb = |tag: u64, log: &Arc<Mutex<Vec<(u64, bool)>>>| -> MapAsyncCb {
        let log = Arc::clone(log);
        Box::new(move |res| log.lock().unwrap().push((tag, res.is_ok())))
    };

    {
        let mut st = map_state.lock().unwrap();
        assert_eq!(
            st.step(BufferMapEvent::RequestMap {
                mode: types::MapMode::Read,
                range: 0..64,
                submission: 1,
                generation: 1,
            }),
            BufferMapEffect::AwaitSubmission { submission: 1, generation: 1 }
        );
        *pending_cb.lock().unwrap() = Some((1, make_cb(1, &results)));
    }
    let cancelled1 = {
        let mut st = map_state.lock().unwrap();
        cancel_pending_map(&mut st, &pending_cb, BufferMapEvent::Unmap)
    };
    assert_eq!(*map_state.lock().unwrap(), BufferMapState::Unmapped);
    cancelled1.expect("unmap must return pending callback")(Err(types::BufferAsyncError));
    assert_eq!(*results.lock().unwrap(), vec![(1, false)]);

    {
        let mut st = map_state.lock().unwrap();
        assert_eq!(
            st.step(BufferMapEvent::RequestMap {
                mode: types::MapMode::Write,
                range: 0..64,
                submission: 2,
                generation: 2,
            }),
            BufferMapEffect::AwaitSubmission { submission: 2, generation: 2 }
        );
        *pending_cb.lock().unwrap() = Some((2, make_cb(2, &results)));
    }
    complete_pending_map(&map_state, &pending_cb, 1, true);
    assert!(matches!(*map_state.lock().unwrap(), BufferMapState::PendingMap { generation: 2, .. }));
    assert_eq!(*results.lock().unwrap(), vec![(1, false)]);

    let cancelled2 = {
        let mut st = map_state.lock().unwrap();
        cancel_pending_map(&mut st, &pending_cb, BufferMapEvent::Destroy)
    };
    assert_eq!(*map_state.lock().unwrap(), BufferMapState::Destroyed);
    cancelled2.expect("destroy must return pending callback")(Err(types::BufferAsyncError));
    assert_eq!(*results.lock().unwrap(), vec![(1, false), (2, false)]);

    complete_pending_map(&map_state, &pending_cb, 2, true);
    assert_eq!(*map_state.lock().unwrap(), BufferMapState::Destroyed);
    assert_eq!(*results.lock().unwrap(), vec![(1, false), (2, false)]);

    let mut st = map_state.lock().unwrap();
    assert_eq!(
        st.step(BufferMapEvent::RequestMap {
            mode: types::MapMode::Read,
            range: 0..64,
            submission: 3,
            generation: 3,
        }),
        BufferMapEffect::CompleteErr
    );
    assert_eq!(*st, BufferMapState::Destroyed);
    assert!(cancel_pending_map(&mut st, &pending_cb, BufferMapEvent::Unmap).is_none());
    assert_eq!(*st, BufferMapState::Destroyed);
}

#[test]
fn destroyed_default_buffer_releases_creation_staging_when_last_view_drops() {
    use crate::dx12::Dx12Instance;
    use crate::types::{
        BufferDescriptor, BufferUsages, DeviceDescriptor, InstanceFlags, PollType,
        RequestAdapterOptions,
    };

    let _pool_guard = crate::dx12::sync::pool_tests::lock_warp_pool_tests();
    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapter = instance
        .request_adapter(&RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        })
        .expect("select WARP adapter");
    let (device, queue) = adapter
        .request_device(&DeviceDescriptor {
            label: Some("dx12_readback_staging_leak"),
            ..Default::default()
        })
        .expect("create WARP D3D12 device");

    let mk_staged = || {
        device
            .create_buffer(&BufferDescriptor {
                label: None,
                size: 64,
                usage: BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
                mapped_at_creation: true,
            })
            .expect("create staged default buffer")
    };

    // 1. Dropping a view on a live (non-destroyed) buffer keeps `creation_staging` intact.
    let buf1 = mk_staged();
    {
        let mut init = buf1.get_mapped_range_mut(0..64).expect("initial write view");
        init.fill(0x11);
    }
    assert!(buf1.creation_staging.lock().unwrap().is_some());

    // 2. Destroying while two disjoint borrowed views are live keeps staging pinned until the
    //    last view drops, then releases the slab for recycling without calling `unmap()`.
    let r1 = buf1.get_mapped_range(0..32).expect("read view");
    let mut w1 = buf1.get_mapped_range_mut(32..64).expect("write view");
    buf1.destroy();
    assert_eq!(buf1.map_state(), BufferMapState::Destroyed);
    assert!(buf1.creation_staging.lock().unwrap().is_some());

    queue.submit(std::iter::empty()).expect("submit while pinned");
    device.poll(PollType::wait_indefinitely()).expect("poll while pinned");
    let pinned = device.upload_ring_stats();
    assert_eq!((pinned.active_slabs, pinned.recycled_slabs), (1, 0));

    drop(r1);
    assert!(buf1.creation_staging.lock().unwrap().is_some());
    w1.fill(0x5A);
    drop(w1);
    assert!(buf1.creation_staging.lock().unwrap().is_none());

    queue.submit(std::iter::empty()).expect("submit after drop");
    device.poll(PollType::wait_indefinitely()).expect("poll after drop");
    let after1 = device.upload_ring_stats();
    assert_eq!((after1.active_slabs, after1.in_flight_slabs, after1.recycled_slabs), (0, 0, 1));

    // 3. Cover the remaining 3 view `Drop` impls: borrowed read, owned read, and owned write.
    let buf2 = mk_staged();
    let r2 = buf2.get_mapped_range(0..64).expect("borrowed read");
    buf2.destroy();
    assert!(buf2.creation_staging.lock().unwrap().is_some());
    drop(r2);
    assert!(buf2.creation_staging.lock().unwrap().is_none());

    let buf3 = mk_staged();
    let r3 = buf3.get_mapped_range_owned(0..64).expect("owned read");
    buf3.destroy();
    assert!(buf3.creation_staging.lock().unwrap().is_some());
    drop(r3);
    assert!(buf3.creation_staging.lock().unwrap().is_none());

    let buf4 = mk_staged();
    let w4 = buf4.get_mapped_range_mut_owned(0..64).expect("owned write");
    buf4.destroy();
    assert!(buf4.creation_staging.lock().unwrap().is_some());
    drop(w4);
    assert!(buf4.creation_staging.lock().unwrap().is_none());

    // Keep all destroyed handles live across retirement to prove cleanup did not rely on drop.
    queue.submit(std::iter::empty()).expect("final submit");
    device.poll(PollType::wait_indefinitely()).expect("final poll");
    let final_stats = device.upload_ring_stats();
    assert_eq!(
        (
            final_stats.active_slabs,
            final_stats.in_flight_slabs,
            final_stats.recycled_slabs,
            final_stats.total_map_calls,
        ),
        (0, 0, 1, 1)
    );
    assert!(queue.sync.upload_ring.try_for_each_staged_buffer_destination(|_| Err(())).is_ok());
    drop((buf1, buf2, buf3, buf4));
}
