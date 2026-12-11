use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc,
};

use super::{PinnedState, compile_slots};

#[test]
fn compile_slots_aborts_before_first_slot_when_pre_cancelled() {
    let cancel = AtomicBool::new(true);
    let built = AtomicUsize::new(0);
    let result: Option<Vec<Option<usize>>> = compile_slots(7, &cancel, |index| {
        built.fetch_add(1, Ordering::Relaxed);
        Some(index)
    });
    assert!(result.is_none(), "pre-cancelled compile_slots must return None");
    assert_eq!(built.load(Ordering::Relaxed), 0, "no slot may compile when pre-cancelled");
}

#[test]
fn compile_slots_short_circuits_remaining_slots_on_cancel() {
    let cancel = AtomicBool::new(false);
    let mut visited = Vec::new();
    let result = compile_slots(7, &cancel, |index| {
        visited.push(index);
        if index == 1 {
            cancel.store(true, Ordering::Release);
        }
        Some(index)
    });
    assert!(result.is_none(), "mid-loop cancellation must discard partial result");
    assert_eq!(visited, vec![0, 1], "slots 2..7 must not run once cancelled");
}

#[test]
fn compile_slots_discards_result_when_cancelled_during_final_slot() {
    let cancel = AtomicBool::new(false);
    let mut visited = Vec::new();
    let result = compile_slots(3, &cancel, |index| {
        visited.push(index);
        if index == 2 {
            cancel.store(true, Ordering::Release);
        }
        Some(index)
    });
    assert!(result.is_none(), "cancel during final slot must suppress cache publish/flush");
    assert_eq!(visited, vec![0, 1, 2]);
}

#[test]
fn compile_slots_completes_all_slots_when_uncancelled() {
    let cancel = AtomicBool::new(false);
    let result = compile_slots(7, &cancel, |index| (index != 3).then_some(index));
    assert_eq!(
        result,
        Some(vec![Some(0), Some(1), Some(2), None, Some(4), Some(5), Some(6)]),
    );
}

#[test]
fn drop_cancels_in_flight_worker_and_joins_before_returning() {
    struct ExitMark(Arc<AtomicBool>);
    impl Drop for ExitMark {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    let (started_tx, started_rx) = mpsc::channel();
    let built_slots = Arc::new(AtomicUsize::new(0));
    let flush_called = Arc::new(AtomicBool::new(false));
    let worker_exited = Arc::new(AtomicBool::new(false));

    let slots_w = Arc::clone(&built_slots);
    let flush_w = Arc::clone(&flush_called);
    let exited_w = Arc::clone(&worker_exited);

    let mut state = PinnedState::default();
    assert!(state.spawn(wgpu::TextureFormat::Bgra8Unorm, move |cancel, sent| {
        let _mark = ExitMark(exited_w);
        let built = compile_slots(7, &cancel, |index| {
            slots_w.fetch_add(1, Ordering::AcqRel);
            if index == 0 {
                started_tx.send(()).ok();
                while !cancel.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
            }
            Some(index)
        });
        if built.is_some() && !cancel.load(Ordering::Acquire) {
            flush_w.store(true, Ordering::Release);
            sent.send(Vec::new()).ok();
        }
    }));
    assert!(state.is_building());
    started_rx.recv().expect("worker entered slot 0");

    drop(state);

    assert!(
        worker_exited.load(Ordering::Acquire),
        "PinnedState::drop must join the worker thread before returning",
    );
    assert_eq!(
        built_slots.load(Ordering::Acquire),
        1,
        "cancellation must abort before compiling slots 1..7",
    );
    assert!(
        !flush_called.load(Ordering::Acquire),
        "cancelled worker must not invoke cache flush or publish results",
    );
}

#[test]
fn drop_joins_previously_cancelled_draining_workers() {
    struct ExitMark(Arc<AtomicBool>);
    impl Drop for ExitMark {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    let (s1_tx, s1_rx) = mpsc::channel();
    let (s2_tx, s2_rx) = mpsc::channel();
    let exited1 = Arc::new(AtomicBool::new(false));
    let exited2 = Arc::new(AtomicBool::new(false));

    let e1 = Arc::clone(&exited1);
    let e2 = Arc::clone(&exited2);

    let mut state = PinnedState::default();
    assert!(state.spawn(wgpu::TextureFormat::Bgra8Unorm, move |cancel, _sent| {
        let _mark = ExitMark(e1);
        s1_tx.send(()).ok();
        while !cancel.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
    }));
    s1_rx.recv().expect("worker 1 started");

    // Replacing the active worker cancels worker 1 into `draining` without blocking.
    assert!(state.spawn(wgpu::TextureFormat::Rgba16Float, move |cancel, _sent| {
        let _mark = ExitMark(e2);
        s2_tx.send(()).ok();
        while !cancel.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
    }));
    s2_rx.recv().expect("worker 2 started");

    drop(state);

    assert!(exited1.load(Ordering::Acquire), "Drop must join draining worker 1");
    assert!(exited2.load(Ordering::Acquire), "Drop must join active worker 2");
}

#[test]
fn drop_ignores_worker_panic_without_propagating() {
    let (started_tx, started_rx) = mpsc::channel();
    let mut state = PinnedState::default();
    assert!(state.spawn(wgpu::TextureFormat::Bgra8Unorm, move |_cancel, _sent| {
        started_tx.send(()).ok();
        panic!("simulated pinned-pipeline compile panic");
    }));
    started_rx.recv().expect("worker started");
    // Must join cleanly without re-panicking on drop.
    drop(state);
}

#[test]
fn scatter_dxbc_slots_places_triangle_by_slot_not_raw_kind() {
    use super::super::{
        PINNED_SLOT_GLYPH, PINNED_SLOT_GLYPH_ATLAS, PINNED_SLOT_IMAGE, PINNED_SLOT_IMAGE_FAST,
        PINNED_SLOT_LAYER, PINNED_SLOT_RECT, PINNED_SLOT_SHADOW, PINNED_SLOT_TRIANGLE, PINNED_SLOTS,
    };

    let full = super::scatter_dxbc_slots(vec![Some("rect"), Some("shadow"), Some("glyph"), Some("tri")]);
    assert_eq!(full.len(), PINNED_SLOTS);
    assert_eq!(full[PINNED_SLOT_RECT], Some("rect"));
    assert_eq!(full[PINNED_SLOT_SHADOW], Some("shadow"));
    assert_eq!(full[PINNED_SLOT_GLYPH], Some("glyph"));
    assert_eq!(full[PINNED_SLOT_TRIANGLE], Some("tri"));
    // Non-DX12 slots (including slot 6 = Layer != kind 6 = Triangle) remain `None`.
    assert_eq!(full[PINNED_SLOT_IMAGE], None);
    assert_eq!(full[PINNED_SLOT_IMAGE_FAST], None);
    assert_eq!(full[PINNED_SLOT_GLYPH_ATLAS], None);
    assert_eq!(full[PINNED_SLOT_LAYER], None);

    // Cold/stale triangle slot leaves slot 7 `None` while preserving core slots.
    let stale_tri = super::scatter_dxbc_slots(vec![Some("rect"), Some("shadow"), Some("glyph"), None]);
    assert_eq!(stale_tri[PINNED_SLOT_RECT], Some("rect"));
    assert_eq!(stale_tri[PINNED_SLOT_TRIANGLE], None);
}

#[test]
fn pinned_state_shared_drop_joins_when_last_and_skips_when_sibling_active() {
    use super::super::coord::{PinnedCoordinator, PinnedKey, PinnedWork, PublishOutcome, SubmitOutcome};

    struct ExitMark(Arc<AtomicBool>);
    impl Drop for ExitMark {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    let coord = Arc::new(PinnedCoordinator::<Vec<Option<wgpu::RenderPipeline>>>::new());
    let key = PinnedKey { format: wgpu::TextureFormat::Bgra8UnormSrgb, precompiled: false };
    let (started_tx, started_rx) = mpsc::channel();
    let exited = Arc::new(AtomicBool::new(false));
    let exited_w = Arc::clone(&exited);

    let SubmitOutcome::InFlight(j1) = coord.submit(
        key,
        || None,
        move || PinnedWork {
            build: Box::new(move |cancel| {
                let _mark = ExitMark(exited_w);
                started_tx.send(()).ok();
                while !cancel.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
                None
            }),
            publish: Box::new(|_| PublishOutcome::Published(None)),
            post_publish: Box::new(|| {}),
        },
    ) else {
        panic!("expected InFlight");
    };
    started_rx.recv().expect("worker started");

    let SubmitOutcome::InFlight(j2) = coord.submit(
        key,
        || None,
        || panic!("second PinnedState must attach to existing build"),
    ) else {
        panic!("expected shared InFlight");
    };

    let mut s1 = PinnedState::default();
    let mut s2 = PinnedState::default();
    s1.attach_shared(key.format, Arc::clone(&coord), j1);
    s2.attach_shared(key.format, Arc::clone(&coord), j2);
    assert!(s1.is_building());
    assert!(s2.is_building());

    // Dropping the first renderer's PinnedState detaches without cancelling or stalling.
    drop(s1);
    assert!(!exited.load(Ordering::Acquire), "shared worker must keep running for s2");

    // Dropping the final renderer's PinnedState cancels and joins the shared worker.
    drop(s2);
    assert!(exited.load(Ordering::Acquire), "last PinnedState::drop must join shared worker");
    assert!(coord.is_idle());
}
