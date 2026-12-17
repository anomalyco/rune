use super::*;
use crate::clock::{FrameRate, RationalTime};
use crate::frame::{CropRect, DisplayGeometry, FrameMemory, Rotation, VideoFrame};
use crate::native_surface::{ByteFrame, ColorInfo, Format};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Barrier, Condvar, mpsc};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[derive(Clone)]
struct MockMetrics {
    opens: Arc<AtomicUsize>,
    seeks: Arc<AtomicUsize>,
    frames_decoded: Arc<AtomicUsize>,
    previews_emitted: Arc<AtomicUsize>,
    batches_seen: Arc<Mutex<Vec<(ThumbnailAssetId, RationalTime, Vec<RationalTime>)>>>,
}

impl MockMetrics {
    fn new() -> Self {
        Self {
            opens: Arc::new(AtomicUsize::new(0)),
            seeks: Arc::new(AtomicUsize::new(0)),
            frames_decoded: Arc::new(AtomicUsize::new(0)),
            previews_emitted: Arc::new(AtomicUsize::new(0)),
            batches_seen: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
struct DecodeGate {
    entered_tx: Arc<Mutex<Option<mpsc::Sender<()>>>>,
    release: Arc<(Mutex<bool>, Condvar)>,
}

#[cfg(not(target_arch = "wasm32"))]
impl DecodeGate {
    fn new() -> (Self, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::channel();
        let gate = Self {
            entered_tx: Arc::new(Mutex::new(Some(tx))),
            release: Arc::new((Mutex::new(false), Condvar::new())),
        };
        (gate, rx)
    }

    fn signal_and_wait(&self) {
        if let Some(tx) = self.entered_tx.lock().unwrap().take() {
            let _ignored = tx.send(());
        }
        let (lock, cv) = &*self.release;
        let mut released = lock.lock().unwrap();
        while !*released {
            released = cv.wait(released).unwrap();
        }
    }

    fn open(&self) {
        let (lock, cv) = &*self.release;
        let mut released = lock.lock().unwrap();
        *released = true;
        cv.notify_all();
    }
}

struct MockGopSession {
    index: GopIndex,
    geometry: DisplayGeometry,
    metrics: MockMetrics,
    frame_release_counter: Option<Arc<AtomicUsize>>,
    session_drop_counter: Option<Arc<AtomicUsize>>,
    #[cfg(not(target_arch = "wasm32"))]
    gate_first_gop: Option<DecodeGate>,
    #[cfg(not(target_arch = "wasm32"))]
    gated_once: bool,
}

impl Drop for MockGopSession {
    fn drop(&mut self) {
        if let Some(ref counter) = self.session_drop_counter {
            counter.fetch_add(1, Ordering::AcqRel);
        }
    }
}

impl MockGopSession {
    fn make_frame(
        &self,
        pts: RationalTime,
        layout: ThumbnailLayout,
        tag: u8,
    ) -> VideoFrame {
        let w = layout.width();
        let h = layout.height();
        let bytes_len = (w as usize) * (h as usize) * 4;
        // Keep test allocations compact while preserving layout dimensions & realistic byte accounting.
        let mut buf = vec![0u8; 16];
        buf[0] = tag;
        let byte_frame = ByteFrame {
            width: 2,
            height: 2,
            format: Format::Bgra,
            color: ColorInfo::default(),
            planes: [buf, Vec::new()],
        };
        let mut builder = VideoFrame::builder_from_bytes(byte_frame, pts.num().unsigned_abs() as u64)
            .unwrap()
            .pts(pts)
            .resident_memory(FrameMemory::cpu(bytes_len as u64));
        if let Some(ref released) = self.frame_release_counter {
            let counter = Arc::clone(released);
            builder = builder.on_release(move || {
                counter.fetch_add(1, Ordering::AcqRel);
            });
        }
        builder.build()
    }
}

impl GopDecoderSession for MockGopSession {
    fn gop_index(&self) -> GopIndex {
        self.index.clone()
    }

    fn source_geometry(&self) -> DisplayGeometry {
        self.geometry
    }

    fn decode_gop_batch(
        &mut self,
        request: &GopDecodeRequest,
        cancel: &StripCancelToken,
        on_frame: &mut dyn FnMut(DecodedThumbnail),
    ) -> Result<(), ThumbnailStripError> {
        // Verify single-pass invariant: targets must always arrive strictly ascending.
        for pair in request.targets.windows(2) {
            assert!(
                pair[0] < pair[1],
                "GOP batch targets must be strictly ascending: {:?} vs {:?}",
                pair[0],
                pair[1]
            );
        }

        self.metrics.seeks.fetch_add(1, Ordering::AcqRel);
        self.metrics.batches_seen.lock().unwrap().push((
            request.asset_id,
            request.seek_pts,
            request.targets.clone(),
        ));

        let layout = resolve_thumbnail_layout(&self.geometry, request.size_spec)?;

        // Emit fast progressive keyframe preview first before walking inter-frames.
        if request.emit_keyframe_preview {
            if cancel.is_cancelled() {
                return Err(ThumbnailStripError::Cancelled);
            }
            let preview_frame = self.make_frame(request.seek_pts, layout, 0xAA);
            self.metrics.previews_emitted.fetch_add(1, Ordering::AcqRel);
            on_frame(DecodedThumbnail {
                requested_pts: request.seek_pts,
                actual_pts: request.seek_pts,
                frame: preview_frame,
                layout,
                quality: ThumbnailQuality::KeyframePreview,
            });
        }

        for (i, &target_pts) in request.targets.iter().enumerate() {
            #[cfg(not(target_arch = "wasm32"))]
            if i == 1
                && !self.gated_once
                && let Some(ref gate) = self.gate_first_gop
            {
                self.gated_once = true;
                gate.signal_and_wait();
            }

            if cancel.is_cancelled() {
                return Err(ThumbnailStripError::Cancelled);
            }
            let exact_frame = self.make_frame(target_pts, layout, (i as u8).wrapping_add(1));
            self.metrics.frames_decoded.fetch_add(1, Ordering::AcqRel);
            on_frame(DecodedThumbnail {
                requested_pts: target_pts,
                actual_pts: target_pts,
                frame: exact_frame,
                layout,
                quality: ThumbnailQuality::Exact,
            });
        }

        Ok(())
    }
}

fn build_mock_pool(
    config: ThumbnailPoolConfig,
    index: GopIndex,
    geometry: DisplayGeometry,
    metrics: MockMetrics,
    release_counter: Option<Arc<AtomicUsize>>,
) -> ThumbnailStripPool {
    let factory_metrics = metrics;
    ThumbnailStripPool::new(
        config,
        Arc::new(move |_asset_id: ThumbnailAssetId| -> Result<Box<dyn GopDecoderSession>, ThumbnailStripError> {
            factory_metrics.opens.fetch_add(1, Ordering::AcqRel);
            Ok(Box::new(MockGopSession {
                index: index.clone(),
                geometry,
                metrics: factory_metrics.clone(),
                frame_release_counter: release_counter.clone(),
                session_drop_counter: None,
                #[cfg(not(target_arch = "wasm32"))]
                gate_first_gop: None,
                #[cfg(not(target_arch = "wasm32"))]
                gated_once: false,
            }))
        }),
    )
}

#[test]
fn single_pass_gop_batching_preserves_slot_order_geometry_and_progressive_callbacks() {
    let metrics = MockMetrics::new();
    let index = GopIndex::uniform(RationalTime::from_secs(2), RationalTime::from_secs(10));
    let geometry = DisplayGeometry::from_coded([1920, 1088])
        .unwrap()
        .with_crop(CropRect::from_size(1920, 1080))
        .unwrap()
        .with_rotation(Rotation::Deg90);

    let pool = build_mock_pool(
        ThumbnailPoolConfig::new().with_progressive_keyframes(true),
        index,
        geometry,
        metrics.clone(),
        None,
    );

    let events: Arc<Mutex<Vec<(usize, &'static str)>>> = Arc::new(Mutex::new(Vec::new()));
    let events_cb = Arc::clone(&events);
    let finished = Arc::new(AtomicBool::new(false));
    let finished_cb = Arc::clone(&finished);

    let asset = ThumbnailAssetId::new(10);
    let request = ThumbnailStripRequest::new(asset)
        .timestamps([
            RationalTime::from_millis(4_800), // slot 0 (GOP 2)
            RationalTime::from_millis(500),   // slot 1 (GOP 0)
            RationalTime::from_millis(1_500), // slot 2 (GOP 0)
            RationalTime::from_millis(4_200), // slot 3 (GOP 2)
            RationalTime::from_millis(500),   // slot 4 (duplicate of slot 1)
            RationalTime::from_millis(-100),  // slot 5 (invalid)
        ])
        .max_size(320)
        .on_sample(Arc::new(move |ev| match ev {
            StripSampleEvent::Preview { slot, .. } => {
                events_cb.lock().unwrap().push((slot, "preview"));
            }
            StripSampleEvent::Ready { slot, .. } => {
                events_cb.lock().unwrap().push((slot, "ready"));
            }
            StripSampleEvent::Failed { slot, .. } => {
                events_cb.lock().unwrap().push((slot, "failed"));
            }
            StripSampleEvent::Cancelled { slot } => {
                events_cb.lock().unwrap().push((slot, "cancelled"));
            }
            StripSampleEvent::BatchFinished { .. } => {
                finished_cb.store(true, Ordering::Release);
            }
        }));

    let handle = pool.samples_at_timestamps_sync(request);
    assert!(handle.is_done());
    assert!(finished.load(Ordering::Acquire));
    assert_eq!(handle.len(), 6);
    assert_eq!(handle.completed(), 6);
    assert_eq!(handle.ready_count(), 5);
    assert_eq!(handle.preview_count(), 0);

    // Only 2 keyframe seeks (GOP 0 and GOP 2) for 4 unique timestamps -> 2 seeks saved.
    assert_eq!(metrics.opens.load(Ordering::Acquire), 1);
    assert_eq!(metrics.seeks.load(Ordering::Acquire), 2);
    assert_eq!(metrics.frames_decoded.load(Ordering::Acquire), 4);
    assert_eq!(metrics.previews_emitted.load(Ordering::Acquire), 2);
    let stats = handle.stats();
    assert_eq!(stats.gop_batches_planned, 2);
    assert_eq!(stats.gop_batches_decoded, 2);
    assert_eq!(stats.seeks_saved, 2);

    // Check rotated upright dimensions (1080x1920 -> 180x320) and exact timestamp mapping.
    for (slot, expected_ms) in [(0, 4_800), (1, 500), (2, 1_500), (3, 4_200), (4, 500)] {
        let state = handle.slot(slot).unwrap();
        let sample = state.exact_sample().unwrap();
        assert_eq!(sample.actual_pts, RationalTime::from_millis(expected_ms));
        assert_eq!(sample.output_size(), [180, 320]);
    }
    assert!(matches!(
        handle.slot(5).unwrap(),
        ThumbnailSlotState::Failed(ThumbnailStripError::InvalidTimestamp(_))
    ));

    // Progressive preview must arrive before exact frame for every valid slot.
    let log = events.lock().unwrap();
    for slot in [0, 1, 2, 3, 4] {
        let prev_pos = log.iter().position(|&e| e == (slot, "preview")).unwrap();
        let ready_pos = log.iter().position(|&e| e == (slot, "ready")).unwrap();
        assert!(prev_pos < ready_pos, "slot {slot} should receive preview before ready");
    }
}

#[test]
fn cache_reuse_and_idle_decoder_pooling_avoid_redundant_seeks() {
    let metrics = MockMetrics::new();
    let index = GopIndex::from_frame_rate(FrameRate::FPS_24, 48, 240);
    let geometry = DisplayGeometry::from_coded([1280, 720]).unwrap();
    let pool = build_mock_pool(
        ThumbnailPoolConfig::new()
            .with_progressive_keyframes(false)
            .with_max_idle_decoders(4),
        index,
        geometry,
        metrics.clone(),
        None,
    );
    let asset = ThumbnailAssetId::new(1);

    // First strip decodes 3 timestamps in GOP 0 (1 open, 1 seek).
    let h1 = pool.samples_at_timestamps_sync(
        ThumbnailStripRequest::new(asset)
            .timestamps([
                RationalTime::from_millis(0),
                RationalTime::from_millis(500),
                RationalTime::from_millis(1_000),
            ])
            .max_size(160),
    );
    assert_eq!(h1.ready_count(), 3);
    assert_eq!(metrics.opens.load(Ordering::Acquire), 1);
    assert_eq!(metrics.seeks.load(Ordering::Acquire), 1);
    assert_eq!(pool.stats().idle_decoders, 1);

    // Exact repeat hits cache completely: zero additional opens or seeks.
    let h2 = pool.samples_at_timestamps_sync(
        ThumbnailStripRequest::new(asset)
            .timestamps([
                RationalTime::from_millis(0),
                RationalTime::from_millis(500),
                RationalTime::from_millis(1_000),
            ])
            .max_size(160),
    );
    assert_eq!(h2.ready_count(), 3);
    assert_eq!(h2.stats().cache_hits, 3);
    assert_eq!(metrics.opens.load(Ordering::Acquire), 1);
    assert_eq!(metrics.seeks.load(Ordering::Acquire), 1);

    // Overlapping strip reuses cached 500ms & 1000ms and reuses the idle decoder for 2500ms.
    let h3 = pool.samples_at_timestamps_sync(
        ThumbnailStripRequest::new(asset)
            .timestamps([
                RationalTime::from_millis(500),
                RationalTime::from_millis(1_000),
                RationalTime::from_millis(2_500),
            ])
            .max_size(160),
    );
    assert_eq!(h3.ready_count(), 3);
    assert_eq!(h3.stats().cache_hits, 2);
    assert_eq!(h3.stats().frames_decoded, 1);
    assert_eq!(metrics.opens.load(Ordering::Acquire), 1);
    assert_eq!(metrics.seeks.load(Ordering::Acquire), 2);

    // Evicting the asset drops both cached thumbnails and its parked idle decoder.
    assert_eq!(pool.evict_asset(asset), 4);
    assert_eq!(pool.stats().idle_decoders, 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn six_take_shot_grid_decodes_fast_in_parallel_without_redundant_seeks() {
    let metrics = MockMetrics::new();
    let index = GopIndex::uniform(RationalTime::from_secs(2), RationalTime::from_secs(6));
    let geometry = DisplayGeometry::from_coded([1920, 1080]).unwrap();
    let pool = build_mock_pool(
        ThumbnailPoolConfig::new()
            .with_max_workers(4)
            .with_cache_budget(ThumbnailCacheBudget::new(256, 32 * 1024 * 1024))
            .with_progressive_keyframes(true),
        index,
        geometry,
        metrics.clone(),
        None,
    );

    // 12 timestamps per take spanning 3 GOPs (4 timestamps per GOP).
    let timestamps: Vec<RationalTime> =
        (0..12).map(|i| RationalTime::from_millis(i * 500)).collect();

    let start = rune_core::time::now();
    let handles: Vec<ThumbnailStripHandle> = (1..=6u64)
        .map(|take_id| {
            pool.samples_at_timestamps(
                ThumbnailStripRequest::new(ThumbnailAssetId::new(take_id))
                    .timestamps(timestamps.clone())
                    .max_size(160),
            )
        })
        .collect();

    for handle in &handles {
        handle.wait();
        assert!(handle.is_done());
        assert_eq!(handle.ready_count(), 12);
    }
    let elapsed = start.elapsed();

    assert!(
        elapsed < Duration::from_millis(500),
        "6-take grid decode took {elapsed:?}, expected well under 500 ms"
    );
    // 6 takes * 3 GOPs = 18 seeks total (saving 54 redundant seeks across 72 thumbnails).
    assert_eq!(metrics.seeks.load(Ordering::Acquire), 18);
    assert_eq!(metrics.frames_decoded.load(Ordering::Acquire), 72);
    let pool_stats = pool.stats();
    assert_eq!(pool_stats.total_gop_batches_executed, 18);
    assert_eq!(pool_stats.total_seeks_saved, 54);
    assert!(pool_stats.cache.resident_memory.total_bytes() <= 32 * 1024 * 1024);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn timeline_zoom_replace_scope_cancels_stale_batch_mid_gop() {
    let metrics = MockMetrics::new();
    let index = GopIndex::uniform(RationalTime::from_secs(2), RationalTime::from_secs(8));
    let geometry = DisplayGeometry::from_coded([1920, 1080]).unwrap();
    let (gate, entered_rx) = DecodeGate::new();
    let gate_holder = Arc::new(Mutex::new(Some(gate.clone())));

    let factory_metrics = metrics.clone();
    let pool = ThumbnailStripPool::new(
        ThumbnailPoolConfig::new()
            .with_max_workers(2)
            .with_progressive_keyframes(false),
        Arc::new(move |_asset_id: ThumbnailAssetId| -> Result<Box<dyn GopDecoderSession>, ThumbnailStripError> {
            factory_metrics.opens.fetch_add(1, Ordering::AcqRel);
            let first_gate = gate_holder.lock().unwrap().take();
            Ok(Box::new(MockGopSession {
                index: index.clone(),
                geometry,
                metrics: factory_metrics.clone(),
                frame_release_counter: None,
                session_drop_counter: None,
                gate_first_gop: first_gate,
                gated_once: false,
            }))
        }),
    );

    let scope = StripScopeId::new(42);
    let asset = ThumbnailAssetId::new(9);

    // Zoom level 1 starts decoding GOP 0 and blocks before target index 1.
    let stale = pool.samples_at_timestamps(
        ThumbnailStripRequest::new(asset)
            .timestamps([
                RationalTime::from_millis(100),
                RationalTime::from_millis(600),
                RationalTime::from_millis(1_100),
                RationalTime::from_millis(4_100),
            ])
            .replace_scope(scope)
            .max_size(160),
    );

    assert!(
        entered_rx.recv_timeout(Duration::from_secs(2)).is_ok(),
        "first GOP batch should reach the mid-GOP gate"
    );

    // Zoom level 2 replaces the scope, immediately cancelling the stale batch's generation.
    let fresh = pool.samples_at_timestamps(
        ThumbnailStripRequest::new(asset)
            .timestamps([
                RationalTime::from_millis(2_200),
                RationalTime::from_millis(2_800),
            ])
            .replace_scope(scope)
            .max_size(160),
    );
    assert!(stale.is_cancelled());
    assert!(!fresh.is_cancelled());
    assert_eq!(stale.generation() + 1, fresh.generation());

    // Release the blocked decoder; stale batch aborts before finishing GOP 0 or starting GOP 2.
    gate.open();
    stale.wait();
    fresh.wait();

    assert!(stale.is_done());
    assert!(stale.stats().cancelled);
    assert!(stale.slot(0).unwrap().is_ready());
    assert!(matches!(stale.slot(1).unwrap(), ThumbnailSlotState::Cancelled));
    assert!(matches!(stale.slot(3).unwrap(), ThumbnailSlotState::Cancelled));
    assert_eq!(stale.stats().gop_batches_decoded, 1);

    assert!(fresh.is_done());
    assert!(!fresh.stats().cancelled);
    assert_eq!(fresh.ready_count(), 2);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn shot_change_global_generation_and_shutdown_cancel_cleanly_with_bounded_memory() {
    let metrics = MockMetrics::new();
    let released = Arc::new(AtomicUsize::new(0));
    let index = GopIndex::uniform(RationalTime::from_secs(2), RationalTime::from_secs(6));
    let geometry = DisplayGeometry::from_coded([1920, 1080]).unwrap();
    let (gate, entered_rx) = DecodeGate::new();
    let gate_holder = Arc::new(Mutex::new(Some(gate.clone())));

    let factory_metrics = metrics.clone();
    let factory_released = Arc::clone(&released);
    let pool = ThumbnailStripPool::new(
        ThumbnailPoolConfig::new()
            .with_max_workers(1)
            .with_cache_budget(ThumbnailCacheBudget::new(4, 256 * 1024))
            .with_progressive_keyframes(false),
        Arc::new(move |_asset_id: ThumbnailAssetId| -> Result<Box<dyn GopDecoderSession>, ThumbnailStripError> {
            factory_metrics.opens.fetch_add(1, Ordering::AcqRel);
            let maybe_gate = gate_holder.lock().unwrap().take();
            Ok(Box::new(MockGopSession {
                index: index.clone(),
                geometry,
                metrics: factory_metrics.clone(),
                frame_release_counter: Some(Arc::clone(&factory_released)),
                session_drop_counter: None,
                gate_first_gop: maybe_gate,
                gated_once: false,
            }))
        }),
    );

    let running = pool.samples_at_timestamps(
        ThumbnailStripRequest::new(ThumbnailAssetId::new(1))
            .timestamps([RationalTime::from_millis(100), RationalTime::from_millis(500)])
            .max_size(160),
    );
    assert!(entered_rx.recv_timeout(Duration::from_secs(2)).is_ok());

    let queued = pool.samples_at_timestamps(
        ThumbnailStripRequest::new(ThumbnailAssetId::new(2))
            .timestamps([RationalTime::from_millis(100), RationalTime::from_millis(500)])
            .max_size(160),
    );

    // Switching shots bumps global generation: queued batch settles immediately; running cancels.
    let generation = pool.advance_global_generation();
    assert_eq!(generation, 1);
    assert!(queued.is_done());
    assert!(matches!(queued.slot(0).unwrap(), ThumbnailSlotState::Cancelled));

    gate.open();
    running.wait();
    assert!(running.is_done());
    assert!(running.stats().cancelled);

    // Shutdown cancels and rejects subsequent requests immediately.
    pool.shutdown();
    let rejected = pool.samples_at_timestamps(
        ThumbnailStripRequest::new(ThumbnailAssetId::new(3))
            .at_secs(1.0)
            .max_size(160),
    );
    assert!(rejected.is_done());
    assert!(matches!(
        rejected.slot(0).unwrap(),
        ThumbnailSlotState::Failed(ThumbnailStripError::PoolShutdown)
    ));

    // Clearing cache and dropping handles deterministically releases decoded frames.
    drop(running);
    drop(queued);
    let _ = pool.cache().clear();
    assert!(released.load(Ordering::Acquire) >= 1);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn panicking_decoder_and_callback_settle_batch_without_leaking_workers() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_cb = Arc::clone(&calls);

    let pool = ThumbnailStripPool::new(
        ThumbnailPoolConfig::new().with_max_workers(2),
        Arc::new(move |asset_id: ThumbnailAssetId| -> Result<Box<dyn GopDecoderSession>, ThumbnailStripError> {
            calls_cb.fetch_add(1, Ordering::AcqRel);
            if asset_id.get() == 0 {
                panic!("simulated decoder open panic");
            }
            Ok(Box::new(MockGopSession {
                index: GopIndex::uniform(RationalTime::from_secs(2), RationalTime::from_secs(4)),
                geometry: DisplayGeometry::from_coded([320, 180]).unwrap(),
                metrics: MockMetrics::new(),
                frame_release_counter: None,
                session_drop_counter: None,
                gate_first_gop: None,
                gated_once: false,
            }))
        }),
    );

    // Trigger panics exceeding max_workers to verify WorkerGuard never leaks worker slots.
    for _ in 0..4 {
        let handle = pool.samples_at_timestamps(
            ThumbnailStripRequest::new(ThumbnailAssetId::new(0))
                .at_secs(0.5)
                .on_sample(Arc::new(|_| panic!("simulated callback panic")))
                .waker(Arc::new(|| panic!("simulated waker panic"))),
        );
        handle.wait();
        assert!(handle.is_done());
        assert!(matches!(
            handle.slot(0).unwrap(),
            ThumbnailSlotState::Failed(ThumbnailStripError::DecodeFailed(_))
        ));
    }

    // Healthy batch still runs and completes promptly.
    let healthy = pool.samples_at_timestamps(
        ThumbnailStripRequest::new(ThumbnailAssetId::new(1))
            .at_secs(0.5)
            .max_size(160),
    );
    healthy.wait();
    assert!(healthy.is_done());
    assert_eq!(healthy.ready_count(), 1);
}

#[test]
fn shared_keyframe_preview_charges_cache_once_per_gop() {
    let metrics = MockMetrics::new();
    let index = GopIndex::uniform(RationalTime::from_secs(4), RationalTime::from_secs(4));
    let geometry = DisplayGeometry::from_coded([160, 90]).unwrap();
    let expected_frame_bytes = 160u64 * 90u64 * 4u64;

    let pool = build_mock_pool(
        ThumbnailPoolConfig::new()
            .with_progressive_keyframes(true)
            .with_cache_budget(ThumbnailCacheBudget::new(64, 64 * 1024 * 1024)),
        index,
        geometry,
        metrics,
        None,
    );

    let cache_for_cb = pool.cache().clone();
    let preview_events = Arc::new(AtomicUsize::new(0));
    let preview_events_cb = Arc::clone(&preview_events);
    let max_entries_during_preview = Arc::new(AtomicUsize::new(0));
    let max_entries_cb = Arc::clone(&max_entries_during_preview);
    let max_bytes_during_preview = Arc::new(AtomicU64::new(0));
    let max_bytes_cb = Arc::clone(&max_bytes_during_preview);

    // 16 sibling targets inside GOP 0 (keyframe at 0ms).
    let timestamps: Vec<RationalTime> =
        (1..=16).map(|i| RationalTime::from_millis(i * 100)).collect();
    let handle = pool.samples_at_timestamps_sync(
        ThumbnailStripRequest::new(ThumbnailAssetId::new(55))
            .timestamps(timestamps)
            .max_size(160)
            .on_sample(Arc::new(move |ev| {
                if let StripSampleEvent::Preview { .. } = ev {
                    preview_events_cb.fetch_add(1, Ordering::AcqRel);
                    let stats = cache_for_cb.stats();
                    max_entries_cb.fetch_max(stats.resident_entries, Ordering::AcqRel);
                    max_bytes_cb
                        .fetch_max(stats.resident_memory.total_bytes(), Ordering::AcqRel);
                }
            })),
    );

    assert!(handle.is_done());
    assert_eq!(handle.ready_count(), 16);
    assert_eq!(preview_events.load(Ordering::Acquire), 16);
    assert_eq!(max_entries_during_preview.load(Ordering::Acquire), 1);
    assert_eq!(max_bytes_during_preview.load(Ordering::Acquire), expected_frame_bytes);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn shutdown_and_checkin_decoder_race_drops_in_flight_session_without_leak() {
    let sessions_dropped = Arc::new(AtomicUsize::new(0));
    let index = GopIndex::uniform(RationalTime::from_secs(2), RationalTime::from_secs(6));
    let geometry = DisplayGeometry::from_coded([1920, 1080]).unwrap();
    let (gate, entered_rx) = DecodeGate::new();
    let gate_holder = Arc::new(Mutex::new(Some(gate.clone())));
    let drop_counter = Arc::clone(&sessions_dropped);

    let pool = ThumbnailStripPool::new(
        ThumbnailPoolConfig::new()
            .with_max_workers(1)
            .with_max_idle_decoders(4)
            .with_progressive_keyframes(false),
        Arc::new(
            move |_asset_id: ThumbnailAssetId| -> Result<Box<dyn GopDecoderSession>, ThumbnailStripError> {
                let maybe_gate = gate_holder.lock().unwrap().take();
                Ok(Box::new(MockGopSession {
                    index: index.clone(),
                    geometry,
                    metrics: MockMetrics::new(),
                    frame_release_counter: None,
                    session_drop_counter: Some(Arc::clone(&drop_counter)),
                    gate_first_gop: maybe_gate,
                    gated_once: false,
                }))
            },
        ),
    );

    let handle = pool.samples_at_timestamps(
        ThumbnailStripRequest::new(ThumbnailAssetId::new(1))
            .timestamps([RationalTime::from_millis(100), RationalTime::from_millis(500)])
            .max_size(160),
    );
    assert!(entered_rx.recv_timeout(Duration::from_secs(2)).is_ok());

    // Shut down while the worker holds the checked-out decoder session.
    pool.shutdown();
    assert_eq!(sessions_dropped.load(Ordering::Acquire), 0);

    // Release the worker; checkin_decoder must observe shutdown and drop the session instead of
    // parking it in idle_decoders.
    gate.open();
    handle.wait();
    assert!(handle.is_done());
    assert!(handle.stats().cancelled);
    assert_eq!(pool.stats().idle_decoders, 0);
    assert_eq!(sessions_dropped.load(Ordering::Acquire), 1);

    // Repeat tight head-to-head races between shutdown() and checkin_decoder() via a barrier.
    struct BarrierSession {
        index: GopIndex,
        geometry: DisplayGeometry,
        barrier: Arc<Barrier>,
        dropped: Arc<AtomicUsize>,
    }

    impl Drop for BarrierSession {
        fn drop(&mut self) {
            self.dropped.fetch_add(1, Ordering::AcqRel);
        }
    }

    impl GopDecoderSession for BarrierSession {
        fn gop_index(&self) -> GopIndex {
            self.index.clone()
        }

        fn source_geometry(&self) -> DisplayGeometry {
            self.geometry
        }

        fn decode_gop_batch(
            &mut self,
            _request: &GopDecodeRequest,
            _cancel: &StripCancelToken,
            _on_frame: &mut dyn FnMut(DecodedThumbnail),
        ) -> Result<(), ThumbnailStripError> {
            self.barrier.wait();
            Ok(())
        }
    }

    for _ in 0..32 {
        let barrier = Arc::new(Barrier::new(2));
        let dropped = Arc::new(AtomicUsize::new(0));
        let b_worker = Arc::clone(&barrier);
        let d_worker = Arc::clone(&dropped);
        let idx = GopIndex::uniform(RationalTime::from_secs(2), RationalTime::from_secs(4));
        let race_pool = ThumbnailStripPool::new(
            ThumbnailPoolConfig::new()
                .with_max_workers(1)
                .with_max_idle_decoders(4)
                .with_progressive_keyframes(false),
            Arc::new(
                move |_asset_id: ThumbnailAssetId| -> Result<Box<dyn GopDecoderSession>, ThumbnailStripError> {
                    Ok(Box::new(BarrierSession {
                        index: idx.clone(),
                        geometry,
                        barrier: Arc::clone(&b_worker),
                        dropped: Arc::clone(&d_worker),
                    }))
                },
            ),
        );

        let batch = race_pool.samples_at_timestamps(
            ThumbnailStripRequest::new(ThumbnailAssetId::new(7))
                .at_secs(0.5)
                .max_size(160),
        );
        barrier.wait();
        race_pool.shutdown();
        batch.wait();

        assert!(batch.is_done());
        assert_eq!(race_pool.stats().idle_decoders, 0);
        assert_eq!(dropped.load(Ordering::Acquire), 1);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn dropping_last_pool_handle_shuts_down_workers_and_releases_decoders() {
    let sessions_dropped = Arc::new(AtomicUsize::new(0));
    let index = GopIndex::uniform(RationalTime::from_secs(2), RationalTime::from_secs(6));
    let geometry = DisplayGeometry::from_coded([1920, 1080]).unwrap();
    let (gate, entered_rx) = DecodeGate::new();
    let gate_holder = Arc::new(Mutex::new(Some(gate.clone())));
    let drop_counter = Arc::clone(&sessions_dropped);

    let pool = ThumbnailStripPool::new(
        ThumbnailPoolConfig::new()
            .with_max_workers(1)
            .with_max_idle_decoders(4)
            .with_progressive_keyframes(false),
        Arc::new(
            move |asset_id: ThumbnailAssetId| -> Result<Box<dyn GopDecoderSession>, ThumbnailStripError> {
                let maybe_gate = if asset_id.get() == 1 {
                    gate_holder.lock().unwrap().take()
                } else {
                    None
                };
                Ok(Box::new(MockGopSession {
                    index: index.clone(),
                    geometry,
                    metrics: MockMetrics::new(),
                    frame_release_counter: None,
                    session_drop_counter: Some(Arc::clone(&drop_counter)),
                    gate_first_gop: maybe_gate,
                    gated_once: false,
                }))
            },
        ),
    );

    // Park one idle decoder for asset 99, then verify dropping a non-last clone keeps the pool
    // alive.
    let warm = pool.samples_at_timestamps_sync(
        ThumbnailStripRequest::new(ThumbnailAssetId::new(99))
            .at_secs(0.5)
            .max_size(160),
    );
    assert_eq!(warm.ready_count(), 1);
    assert_eq!(pool.stats().idle_decoders, 1);
    assert_eq!(sessions_dropped.load(Ordering::Acquire), 0);

    let extra_handle = pool.clone();
    drop(extra_handle);
    assert_eq!(pool.stats().idle_decoders, 1);
    assert_eq!(sessions_dropped.load(Ordering::Acquire), 0);

    // Block the single worker on asset 1 and enqueue asset 2 behind it.
    let running = pool.samples_at_timestamps(
        ThumbnailStripRequest::new(ThumbnailAssetId::new(1))
            .timestamps([RationalTime::from_millis(100), RationalTime::from_millis(500)])
            .max_size(160),
    );
    assert!(entered_rx.recv_timeout(Duration::from_secs(2)).is_ok());

    let queued = pool.samples_at_timestamps(
        ThumbnailStripRequest::new(ThumbnailAssetId::new(2))
            .timestamps([RationalTime::from_millis(100), RationalTime::from_millis(500)])
            .max_size(160),
    );
    assert!(!queued.is_done());

    // Dropping the last pool handle triggers shutdown: queued batch settles as cancelled, parked
    // idle decoder is dropped immediately, and the running batch is cancelled.
    drop(pool);
    assert_eq!(sessions_dropped.load(Ordering::Acquire), 1);
    assert!(queued.is_done());
    assert!(matches!(queued.slot(0).unwrap(), ThumbnailSlotState::Cancelled));
    assert!(running.is_cancelled());

    // Once unblocked, the in-flight worker drops its checked-out session and exits cleanly.
    gate.open();
    running.wait();
    assert!(running.is_done());
    assert!(running.stats().cancelled);
    assert_eq!(sessions_dropped.load(Ordering::Acquire), 2);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn wait_waits_for_callbacks_and_drops_worker_batch_state() {
    let released = Arc::new(AtomicUsize::new(0));
    let pool = build_mock_pool(
        ThumbnailPoolConfig::new().with_max_workers(1).with_progressive_keyframes(false),
        GopIndex::uniform(RationalTime::from_secs(2), RationalTime::from_secs(4)),
        DisplayGeometry::from_coded([160, 90]).unwrap(),
        MockMetrics::new(),
        Some(Arc::clone(&released)),
    );

    let sentinel = Arc::new(());
    let sentinel_cb = Arc::clone(&sentinel);
    let (entered_tx, entered_rx) = mpsc::channel();
    let entered_tx = Mutex::new(Some(entered_tx));
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = Mutex::new(release_rx);
    let finished_done = Arc::new(AtomicBool::new(false));
    let finished_cb = Arc::clone(&finished_done);
    let finished_waker = Arc::clone(&finished_done);
    let woke_after_finish = Arc::new(AtomicBool::new(false));
    let woke_cb = Arc::clone(&woke_after_finish);

    let handle = pool.samples_at_timestamps(
        ThumbnailStripRequest::new(ThumbnailAssetId::new(1))
            .at_secs(0.5)
            .max_size(160)
            .on_sample(Arc::new(move |ev| {
                assert!(Arc::strong_count(&sentinel_cb) >= 1);
                if let StripSampleEvent::BatchFinished { .. } = ev {
                    if let Some(tx) = entered_tx.lock().unwrap().take() {
                        tx.send(()).ok();
                    }
                    release_rx.lock().unwrap().recv_timeout(Duration::from_secs(2)).ok();
                    finished_cb.store(true, Ordering::SeqCst);
                }
            }))
            .waker(Arc::new(move || {
                if finished_waker.load(Ordering::SeqCst) {
                    woke_cb.store(true, Ordering::SeqCst);
                }
            })),
    );

    let waiter = handle.clone();
    let (wait_tx, wait_rx) = mpsc::channel();
    let wait_thread = std::thread::spawn(move || {
        waiter.wait();
        drop(waiter);
        wait_tx.send(()).ok();
    });

    assert!(entered_rx.recv_timeout(Duration::from_secs(2)).is_ok());
    assert!(
        wait_rx.recv_timeout(Duration::from_millis(50)).is_err(),
        "wait() returned before BatchFinished callback finished"
    );
    release_tx.send(()).unwrap();
    assert!(wait_rx.recv_timeout(Duration::from_secs(2)).is_ok());
    wait_thread.join().unwrap();

    assert!(handle.is_done());
    assert!(finished_done.load(Ordering::SeqCst));
    assert!(woke_after_finish.load(Ordering::SeqCst));
    drop(handle);
    assert_eq!(Arc::strong_count(&sentinel), 1, "worker held BatchState past wait()");
    let _ = pool.cache().clear();
    assert_eq!(released.load(Ordering::Acquire), 1);
}