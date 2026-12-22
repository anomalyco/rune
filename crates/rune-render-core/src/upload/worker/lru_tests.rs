//! Regression tests for pinned-slot protection, deduplicated recording, true `last_used` LRU
//! eviction, and immediate trimming on unpin in [`super`].

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::Duration;

use rune_image::{
    GpuImageUploader, GpuResidentSlot, GpuUploadPayload, Image, ImageCache, ImageId,
    register_gpu_uploader_no_flush, unregister_gpu_uploader,
};

use super::super::{ImageUploadWorker, UploadJobQueue, WORKER_REGISTRY, WorkerState};
use super::ResidentRecord;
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

        let worker = Arc::new(ImageUploadWorker {
            device_key,
            device_id: None,
            max_texture_dim: 4096,
            alive: Arc::clone(&alive),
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
        let _guard = WorkerGuard { device_key, worker: Arc::clone(&worker) };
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
        let st = self.worker.state.lock().unwrap_or_else(|e| e.into_inner());
        (st.resident_bytes, st.lru.len())
    }
}

impl Drop for TestFixture {
    fn drop(&mut self) {
        for slot in &self.slots {
            while slot.is_pinned() {
                slot.unpin();
            }
        }
        self.alive.store(false, Ordering::Release);
    }
}

#[test]
fn pinned_slots_survive_record_resident_over_budget_and_evict_stale() {
    let fx = TestFixture::new(0xfeed_11446_01, 3, 2, 100);
    for slot in &fx.slots {
        slot.pin();
        fx.worker.record_resident(Arc::downgrade(slot), 60);
    }
    for (i, img) in fx.images.iter().enumerate() {
        assert!(img.is_resident_on(fx.device_key), "pinned image {i} must stay resident");
    }
    assert_eq!(fx.resident_bytes_and_len(), (180, 3));

    // Pinned slots also survive stale eviction with an empty keep-set past min_age.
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
    fx.slots[0].pin();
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
    // Seed slot 0 (unpinned) alongside pinned slots 1 and 2 at the same timestamp (150 > 100).
    fx.slots[1].pin();
    fx.slots[2].pin();
    {
        let mut st = fx.worker.state.lock().unwrap_or_else(|e| e.into_inner());
        st.lru.push_back(ResidentRecord { slot: Arc::downgrade(&fx.slots[0]), bytes: 50, last_used: t0 });
        st.lru.push_back(ResidentRecord { slot: Arc::downgrade(&fx.slots[1]), bytes: 50, last_used: t0 });
        st.lru.push_back(ResidentRecord { slot: Arc::downgrade(&fx.slots[2]), bytes: 50, last_used: t0 });
        st.resident_bytes = 150;
    }

    // Unpin slot 1: `on_slots_unpinned` refreshes slot 1's recency and trims 150 -> 100 by
    // evicting the older unpinned slot 0 while keeping the just-unpinned slot 1 and pinned slot 2.
    fx.slots[1].unpin();
    let uploader: &dyn GpuImageUploader = &*fx.worker;
    uploader.on_slots_unpinned(&[Arc::clone(&fx.slots[1])]);
    assert!(!fx.images[0].is_resident_on(fx.device_key), "older unpinned slot 0 must evict first");
    assert!(fx.images[1].is_resident_on(fx.device_key), "just-unpinned slot 1 must stay after recency refresh");
    assert!(fx.images[2].is_resident_on(fx.device_key), "still-pinned slot 2 must stay");
    assert_eq!(fx.resident_bytes_and_len(), (100, 2));

    // Shrink max_entries to 1: slot 1 evicts immediately while pinned slot 2 stays.
    super::super::set_resident_budget_for_test(fx.device_key, 1, 100);
    assert!(!fx.images[1].is_resident_on(fx.device_key), "unpinned slot 1 must evict past max_entries");
    assert!(fx.images[2].is_resident_on(fx.device_key), "pinned slot 2 must survive");
    assert_eq!(fx.resident_bytes_and_len(), (50, 1));
}
