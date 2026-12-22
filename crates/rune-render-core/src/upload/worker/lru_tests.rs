//! Regression tests for per-device pinned-slot protection, deduplicated recording, true
//! `last_used` LRU eviction, cross-device isolation, eviction-vs-pin race recovery, and immediate
//! trimming on unpin in [`super`].

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::Duration;

use rune_image::{
    GpuImageUploader, GpuResidentSlot, GpuUploadPayload, Image, ImageCache, ImageId,
    register_gpu_uploader_no_flush, unregister_gpu_uploader,
};

use super::super::{ImageUploadWorker, UploadJobQueue, WORKER_REGISTRY, WorkerState};
use super::{PopCandidate, ResidentRecord, SkipSet, pop_next_over_budget_locked};
use crate::upload::tail_pool::DeviceTailPool;

struct CaptureUploader {
    device_key: u64,
    wanted: Vec<ImageId>,
    alive: Arc<AtomicBool>,
    enqueued: Mutex<Vec<GpuUploadPayload>>,
}

impl GpuImageUploader for CaptureUploader {
    fn device_key(&self) -> u64 {
        self.device_key
    }

    fn max_texture_dim(&self) -> u32 {
        4096
    }

    fn is_live(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    fn enqueue(&self, payload: GpuUploadPayload) -> bool {
        if !self.is_live()
            || payload.target_tail_level.is_some()
            || !self.wanted.contains(&payload.id)
        {
            return false;
        }
        self.enqueued
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(payload);
        true
    }
}

struct UploaderGuard(Arc<CaptureUploader>);

impl Drop for UploaderGuard {
    fn drop(&mut self) {
        self.0.alive.store(false, Ordering::Release);
        unregister_gpu_uploader(self.0.device_key);
    }
}

struct WorkerGuard {
    device_key: u64,
    worker: Arc<ImageUploadWorker>,
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        self.worker.alive.store(false, Ordering::Release);
        let mut reg = WORKER_REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        reg.retain(|(_, w)| w.upgrade().is_some_and(|u| u.device_key != self.device_key));
    }
}

fn make_registered_worker(
    device_key: u64,
    alive: Arc<AtomicBool>,
    max_entries: usize,
    max_bytes: u64,
) -> (Arc<ImageUploadWorker>, WorkerGuard) {
    let worker = Arc::new(ImageUploadWorker {
        device_key,
        device_id: None,
        max_texture_dim: 4096,
        alive,
        lost: Arc::new(AtomicBool::new(false)),
        tail_pool: DeviceTailPool::new(device_key, 4096),
        state: Mutex::new(WorkerState {
            closed: false,
            active_workers: 0,
            queue: UploadJobQueue::default(),
            gpu: None,
            lru: VecDeque::new(),
            resident_bytes: 0,
            max_entries,
            max_bytes,
        }),
        done_cvar: Condvar::new(),
    });
    WORKER_REGISTRY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((None, Arc::downgrade(&worker)));
    let guard = WorkerGuard { device_key, worker: Arc::clone(&worker) };
    (worker, guard)
}

fn worker_stats(worker: &ImageUploadWorker) -> (u64, usize) {
    let st = worker.state.lock().unwrap_or_else(|e| e.into_inner());
    (st.resident_bytes, st.lru.len())
}

struct TestFixture {
    device_key: u64,
    alive: Arc<AtomicBool>,
    images: Vec<Image>,
    slots: Vec<Arc<GpuResidentSlot>>,
    worker: Arc<ImageUploadWorker>,
    _guard: WorkerGuard,
    #[cfg(feature = "test-hooks")]
    _scope: rune_image::GpuBudgetTestScopeGuard,
    _budget_lock: std::sync::MutexGuard<'static, ()>,
}

impl TestFixture {
    fn new(device_key: u64, count: usize, max_entries: usize, max_bytes: u64) -> Self {
        let _budget_lock = crate::upload::images::tests::BUDGET_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "test-hooks")]
        let _scope = rune_image::enter_gpu_budget_test_scope();
        let cache = ImageCache::new(Arc::new(|| {}));
        let images: Vec<Image> = (0..count)
            .map(|i| {
                let mut px = vec![0x42u8; 16 * 16 * 4];
                px[0] = (i as u8).wrapping_add(1);
                let img = cache.rgba(16, 16, px);
                assert_eq!(img.wait(), Ok([16, 16]));
                img
            })
            .collect();
        let alive = Arc::new(AtomicBool::new(true));
        let uploader = Arc::new(CaptureUploader {
            device_key,
            wanted: images.iter().map(Image::id).collect(),
            alive: Arc::new(AtomicBool::new(true)),
            enqueued: Mutex::new(Vec::new()),
        });
        let uploader_guard = UploaderGuard(Arc::clone(&uploader));
        assert!(register_gpu_uploader_no_flush(
            Arc::downgrade(&uploader) as Weak<dyn GpuImageUploader>,
        ));
        for img in &images {
            img.warm();
        }
        let payloads = std::mem::take(
            &mut *uploader.enqueued.lock().unwrap_or_else(|e| e.into_inner()),
        );
        let mut slots = Vec::with_capacity(count);
        for (i, img) in images.iter().enumerate() {
            let payload = payloads
                .iter()
                .find(|p| p.id == img.id())
                .expect("warmed image enqueued");
            let slot = payload
                .publish(device_key, Arc::downgrade(&alive), Arc::new(i as u8))
                .expect("slot published")
                .upgrade()
                .expect("slot alive");
            slots.push(slot);
        }
        drop(uploader_guard);
        for (i, img) in images.iter().enumerate() {
            assert!(img.is_resident_on(device_key), "image {i} not resident after publish");
        }
        let (worker, _guard) =
            make_registered_worker(device_key, Arc::clone(&alive), max_entries, max_bytes);
        rune_core::render_used::mark_image();
        Self {
            device_key,
            alive,
            images,
            slots,
            worker,
            _guard,
            #[cfg(feature = "test-hooks")]
            _scope,
            _budget_lock,
        }
    }

    fn resident_bytes_and_len(&self) -> (u64, usize) {
        worker_stats(&self.worker)
    }
}

impl Drop for TestFixture {
    fn drop(&mut self) {
        for slot in &self.slots {
            while slot.is_pinned_for_device(self.device_key) {
                slot.unpin_for_device(self.device_key);
            }
        }
        self.alive.store(false, Ordering::Release);
    }
}

#[test]
fn pinned_slots_survive_record_resident_over_budget_and_evict_stale() {
    let fx = TestFixture::new(0xfeed_11446_01, 3, 2, 100);
    for slot in &fx.slots {
        slot.pin_for_device(fx.device_key);
        fx.worker.record_resident(Arc::downgrade(slot), 60);
    }
    for (i, img) in fx.images.iter().enumerate() {
        assert!(img.is_resident_on(fx.device_key), "pinned image {i} must stay resident");
    }
    assert_eq!(fx.resident_bytes_and_len(), (180, 3));

    // Pinned slots also survive stale eviction with an empty keep-set past min_age, and their LRU
    // accounting is preserved after `evict_device_if_unpinned` rejects eviction.
    let later = rune_core::time::now() + Duration::from_secs(600);
    assert!(!super::super::evict_stale_for_device(
        fx.device_key,
        &Default::default(),
        later,
        Duration::from_secs(2),
    ));
    for (i, img) in fx.images.iter().enumerate() {
        assert!(img.is_resident_on(fx.device_key), "pinned image {i} must survive evict_stale");
    }
    assert_eq!(fx.resident_bytes_and_len(), (180, 3));
}

#[test]
fn record_resident_deduplicates_existing_slot_without_double_counting() {
    let fx = TestFixture::new(0xfeed_11446_02, 2, 4, 200);
    fx.worker.record_resident(Arc::downgrade(&fx.slots[0]), 60);
    fx.worker.record_resident(Arc::downgrade(&fx.slots[1]), 60);
    fx.worker.record_resident(Arc::downgrade(&fx.slots[0]), 80);
    assert_eq!(fx.resident_bytes_and_len(), (140, 2));
    assert!(fx.images[0].is_resident_on(fx.device_key));
    assert!(fx.images[1].is_resident_on(fx.device_key));
}

#[test]
fn pop_over_budget_evicts_only_unpinned_in_true_last_used_lru_order() {
    let fx = TestFixture::new(0xfeed_11446_03, 4, 8, 120);
    let t0 = rune_core::time::now();
    // slot 0 is oldest (pinned), slot 1 is unpinned (refreshed to newest below),
    // slot 2 is unpinned (becomes oldest evictable), slot 3 is newly recorded (protected).
    fx.slots[0].pin_for_device(fx.device_key);
    {
        let mut st = fx.worker.state.lock().unwrap_or_else(|e| e.into_inner());
        st.lru.push_back(ResidentRecord { slot: Arc::downgrade(&fx.slots[0]), bytes: 40, last_used: t0 });
        st.lru.push_back(ResidentRecord { slot: Arc::downgrade(&fx.slots[1]), bytes: 40, last_used: t0 + Duration::from_secs(1) });
        st.lru.push_back(ResidentRecord { slot: Arc::downgrade(&fx.slots[2]), bytes: 40, last_used: t0 + Duration::from_secs(2) });
        st.resident_bytes = 120;
    }
    let mut active = rune_core::HashSet::default();
    active.insert(Arc::as_ptr(&fx.slots[1]) as usize);
    super::super::touch_active_for_device(fx.device_key, &active, t0 + Duration::from_secs(10));

    fx.worker.record_resident(Arc::downgrade(&fx.slots[3]), 40);
    assert!(fx.images[0].is_resident_on(fx.device_key), "pinned slot 0 must stay");
    assert!(fx.images[1].is_resident_on(fx.device_key), "recently touched slot 1 must stay");
    assert!(!fx.images[2].is_resident_on(fx.device_key), "oldest unpinned slot 2 must evict");
    assert!(fx.images[3].is_resident_on(fx.device_key), "newly recorded slot 3 must stay");
    assert_eq!(fx.resident_bytes_and_len(), (120, 3));
}

#[test]
fn on_slots_unpinned_refreshes_recency_and_trims_excess_immediately() {
    let fx = TestFixture::new(0xfeed_11446_04, 3, 8, 100);
    let t0 = rune_core::time::now();
    fx.slots[1].pin_for_device(fx.device_key);
    fx.slots[2].pin_for_device(fx.device_key);
    {
        let mut st = fx.worker.state.lock().unwrap_or_else(|e| e.into_inner());
        st.lru.push_back(ResidentRecord { slot: Arc::downgrade(&fx.slots[0]), bytes: 50, last_used: t0 });
        st.lru.push_back(ResidentRecord { slot: Arc::downgrade(&fx.slots[1]), bytes: 50, last_used: t0 });
        st.lru.push_back(ResidentRecord { slot: Arc::downgrade(&fx.slots[2]), bytes: 50, last_used: t0 });
        st.resident_bytes = 150;
    }

    fx.slots[1].unpin_for_device(fx.device_key);
    let uploader: &dyn GpuImageUploader = &*fx.worker;
    uploader.on_slots_unpinned(&[Arc::clone(&fx.slots[1])]);
    assert!(!fx.images[0].is_resident_on(fx.device_key), "older unpinned slot 0 must evict first");
    assert!(fx.images[1].is_resident_on(fx.device_key), "just-unpinned slot 1 must stay after recency refresh");
    assert!(fx.images[2].is_resident_on(fx.device_key), "still-pinned slot 2 must stay");
    assert_eq!(fx.resident_bytes_and_len(), (100, 2));

    super::super::set_resident_budget_for_test(fx.device_key, 1, 100);
    assert!(!fx.images[1].is_resident_on(fx.device_key), "unpinned slot 1 must evict past max_entries");
    assert!(fx.images[2].is_resident_on(fx.device_key), "pinned slot 2 must survive");
    assert_eq!(fx.resident_bytes_and_len(), (50, 1));
}

#[test]
fn cross_device_pin_only_protects_pinned_device() {
    const DEV_A: u64 = 0xfeed_11446_05;
    const DEV_B: u64 = 0xfeed_11446_06;
    let _budget_lock = crate::upload::images::tests::BUDGET_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    #[cfg(feature = "test-hooks")]
    let _scope = rune_image::enter_gpu_budget_test_scope();

    let cache = ImageCache::new(Arc::new(|| {}));
    let mut px0 = vec![0x11u8; 16 * 16 * 4];
    px0[0] = 1;
    let mut px1 = vec![0x22u8; 16 * 16 * 4];
    px1[0] = 2;
    let img0 = cache.rgba(16, 16, px0);
    let img1 = cache.rgba(16, 16, px1);
    assert_eq!(img0.wait(), Ok([16, 16]));
    assert_eq!(img1.wait(), Ok([16, 16]));

    let alive_a = Arc::new(AtomicBool::new(true));
    let alive_b = Arc::new(AtomicBool::new(true));
    let up_a = Arc::new(CaptureUploader {
        device_key: DEV_A,
        wanted: vec![img0.id(), img1.id()],
        alive: Arc::new(AtomicBool::new(true)),
        enqueued: Mutex::new(Vec::new()),
    });
    let up_b = Arc::new(CaptureUploader {
        device_key: DEV_B,
        wanted: vec![img0.id(), img1.id()],
        alive: Arc::new(AtomicBool::new(true)),
        enqueued: Mutex::new(Vec::new()),
    });
    let guard_a = UploaderGuard(Arc::clone(&up_a));
    let guard_b = UploaderGuard(Arc::clone(&up_b));
    assert!(register_gpu_uploader_no_flush(Arc::downgrade(&up_a) as Weak<dyn GpuImageUploader>));
    assert!(register_gpu_uploader_no_flush(Arc::downgrade(&up_b) as Weak<dyn GpuImageUploader>));

    img0.warm();
    img1.warm();
    let p_a = std::mem::take(&mut *up_a.enqueued.lock().unwrap_or_else(|e| e.into_inner()));
    let p_b = std::mem::take(&mut *up_b.enqueued.lock().unwrap_or_else(|e| e.into_inner()));
    let slot0 = p_a.iter().find(|p| p.id == img0.id()).expect("a0")
        .publish(DEV_A, Arc::downgrade(&alive_a), Arc::new(1u8)).expect("pub a0").upgrade().unwrap();
    let _ = p_b.iter().find(|p| p.id == img0.id()).expect("b0")
        .publish(DEV_B, Arc::downgrade(&alive_b), Arc::new(2u8)).expect("pub b0");
    let slot1 = p_a.iter().find(|p| p.id == img1.id()).expect("a1")
        .publish(DEV_A, Arc::downgrade(&alive_a), Arc::new(3u8)).expect("pub a1").upgrade().unwrap();
    let _ = p_b.iter().find(|p| p.id == img1.id()).expect("b1")
        .publish(DEV_B, Arc::downgrade(&alive_b), Arc::new(4u8)).expect("pub b1");
    drop(guard_a);
    drop(guard_b);

    let (worker_a, _wg_a) = make_registered_worker(DEV_A, Arc::clone(&alive_a), 8, 60);
    let (worker_b, _wg_b) = make_registered_worker(DEV_B, Arc::clone(&alive_b), 8, 60);
    rune_core::render_used::mark_image();

    // Pin slot0 only on DEV_A. Recording slot0 then slot1 (50 bytes each > 60) must keep slot0 on
    // DEV_A while evicting slot0 on DEV_B.
    slot0.pin_for_device(DEV_A);
    worker_a.record_resident(Arc::downgrade(&slot0), 50);
    worker_b.record_resident(Arc::downgrade(&slot0), 50);
    worker_a.record_resident(Arc::downgrade(&slot1), 50);
    worker_b.record_resident(Arc::downgrade(&slot1), 50);

    assert!(img0.is_resident_on(DEV_A), "slot0 pinned on DEV_A must stay on DEV_A");
    assert!(!img0.is_resident_on(DEV_B), "slot0 pinned only on DEV_A must evict on DEV_B");
    assert!(img1.is_resident_on(DEV_A));
    assert!(img1.is_resident_on(DEV_B));
    assert_eq!(worker_stats(&worker_a), (100, 2));
    assert_eq!(worker_stats(&worker_b), (50, 1));

    slot0.unpin_for_device(DEV_A);
    alive_a.store(false, Ordering::Release);
    alive_b.store(false, Ordering::Release);
}

#[test]
fn eviction_vs_pin_race_restores_lru_accounting_and_evicts_next_victim() {
    let fx = TestFixture::new(0xfeed_11446_07, 3, 8, 100);
    let t0 = rune_core::time::now();
    {
        let mut st = fx.worker.state.lock().unwrap_or_else(|e| e.into_inner());
        st.lru.push_back(ResidentRecord { slot: Arc::downgrade(&fx.slots[0]), bytes: 50, last_used: t0 });
        st.lru.push_back(ResidentRecord { slot: Arc::downgrade(&fx.slots[1]), bytes: 50, last_used: t0 + Duration::from_secs(1) });
        st.lru.push_back(ResidentRecord { slot: Arc::downgrade(&fx.slots[2]), bytes: 50, last_used: t0 + Duration::from_secs(2) });
        st.resident_bytes = 150;
    }

    // Pop oldest unpinned candidate (slot 0) and drop worker mutex before pinning on the UI side.
    let PopCandidate::Ready(rec0, arc0) = ({
        let mut st = fx.worker.state.lock().unwrap_or_else(|e| e.into_inner());
        pop_next_over_budget_locked(&mut st, None, &SkipSet::default())
    }) else {
        panic!("expected candidate");
    };
    assert!(Arc::ptr_eq(&arc0, &fx.slots[0]));
    assert_eq!(fx.resident_bytes_and_len(), (100, 2));

    fx.slots[0].pin_for_device(fx.device_key);
    assert!(!fx.worker.commit_eviction_candidate(rec0, arc0));
    assert!(fx.images[0].is_resident_on(fx.device_key), "raced pin must prevent eviction");
    assert_eq!(fx.resident_bytes_and_len(), (150, 3), "LRU accounting must restore cleanly");

    // A subsequent over-budget pass skips pinned slot 0 and evicts slot 1 instead.
    fx.worker.evict_over_budget(None);
    assert!(fx.images[0].is_resident_on(fx.device_key));
    assert!(!fx.images[1].is_resident_on(fx.device_key), "next oldest unpinned victim must evict");
    assert!(fx.images[2].is_resident_on(fx.device_key));
    assert_eq!(fx.resident_bytes_and_len(), (100, 2));

    // Concurrent `record_resident` during a raced restore must not duplicate entry or double-count.
    {
        let mut st = fx.worker.state.lock().unwrap_or_else(|e| e.into_inner());
        st.max_bytes = 200;
        st.lru.push_back(ResidentRecord { slot: Arc::downgrade(&fx.slots[1]), bytes: 50, last_used: t0 });
        st.resident_bytes = 150;
        st.max_bytes = 100;
    }
    let mut skip = SkipSet::default();
    skip.push(Arc::clone(&fx.slots[0]));
    let PopCandidate::Ready(rec2, arc2) = ({
        let mut st = fx.worker.state.lock().unwrap_or_else(|e| e.into_inner());
        pop_next_over_budget_locked(&mut st, None, &skip)
    }) else {
        panic!("expected candidate 2");
    };
    assert!(Arc::ptr_eq(&arc2, &fx.slots[1]));
    fx.slots[1].pin_for_device(fx.device_key);
    fx.slots[2].pin_for_device(fx.device_key);
    fx.worker.record_resident(Arc::downgrade(&fx.slots[1]), 70);
    assert!(!fx.worker.commit_eviction_candidate(rec2, arc2));
    assert_eq!(fx.resident_bytes_and_len(), (170, 3));
}

#[test]
fn lost_unpin_before_eviction_restore_is_rechecked_and_evicted() {
    let fx = TestFixture::new(0xfeed_11446_08, 3, 8, 100);
    let t0 = rune_core::time::now();
    fx.slots[0].pin_for_device(fx.device_key);
    fx.slots[1].pin_for_device(fx.device_key);
    fx.slots[2].pin_for_device(fx.device_key);
    {
        let mut st = fx.worker.state.lock().unwrap_or_else(|e| e.into_inner());
        st.lru.push_back(ResidentRecord { slot: Arc::downgrade(&fx.slots[0]), bytes: 50, last_used: t0 });
        st.lru.push_back(ResidentRecord { slot: Arc::downgrade(&fx.slots[1]), bytes: 50, last_used: t0 + Duration::from_secs(1) });
        st.lru.push_back(ResidentRecord { slot: Arc::downgrade(&fx.slots[2]), bytes: 50, last_used: t0 + Duration::from_secs(2) });
        st.resident_bytes = 150;
    }

    // Worker pops slot 0 (temporarily lowering resident_bytes from 150 to 100) and eviction is
    // rejected while slot 0 is still pinned.
    let PopCandidate::Ready(rec0, arc0) = ({
        let mut st = fx.worker.state.lock().unwrap_or_else(|e| e.into_inner());
        pop_next_over_budget_locked(&mut st, None, &SkipSet::default())
    }) else {
        panic!("expected candidate 0");
    };
    assert!(Arc::ptr_eq(&arc0, &fx.slots[0]));
    assert!(!arc0.evict_device_if_unpinned(fx.device_key));
    assert_eq!(fx.resident_bytes_and_len(), (100, 2));

    // UI unpins slot 0 and calls on_slots_unpinned BEFORE worker restores rec0; it sees the
    // temporarily reduced resident_bytes (100 <= 100) and skips trimming.
    fx.slots[0].unpin_for_device(fx.device_key);
    let uploader: &dyn GpuImageUploader = &*fx.worker;
    uploader.on_slots_unpinned(&[Arc::clone(&fx.slots[0])]);
    assert!(fx.images[0].is_resident_on(fx.device_key));
    assert_eq!(fx.resident_bytes_and_len(), (100, 2));

    // Worker restores rec0, observes it is now unpinned, records all three in SkipSet, and the
    // post-restore recheck removes slot 0 and evicts it back within max_bytes.
    assert!(fx.worker.restore_rejected_candidate(rec0, &arc0));
    assert_eq!(fx.resident_bytes_and_len(), (150, 3));
    let mut skipped = SkipSet::default();
    skipped.push(Arc::clone(&fx.slots[0]));
    skipped.push(Arc::clone(&fx.slots[1]));
    skipped.push(Arc::clone(&fx.slots[2]));
    fx.worker.evict_over_budget_with_skipped(None, skipped, true);
    assert!(!fx.images[0].is_resident_on(fx.device_key), "unpinned slot 0 must be evicted after restore recheck");
    assert!(fx.images[1].is_resident_on(fx.device_key));
    assert!(fx.images[2].is_resident_on(fx.device_key));
    assert_eq!(fx.resident_bytes_and_len(), (100, 2));
}
