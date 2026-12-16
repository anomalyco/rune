use super::*;
use crate::clock::FrameIndex;
use crate::native_surface::{ByteFrame, ColorInfo, Format};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn make_frame(
    id: u64,
    stream_id: u64,
    frame_idx: i64,
    memory: FrameMemory,
    released: &Arc<AtomicUsize>,
) -> VideoFrame {
    let cb = Arc::clone(released);
    let bytes = ByteFrame {
        width: 2,
        height: 2,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [vec![0u8; 16], Vec::new()],
    };
    VideoFrame::builder_from_bytes(bytes, id)
        .unwrap()
        .stream_id(stream_id)
        .frame_index(FrameIndex::new(frame_idx))
        .resident_memory(memory)
        .on_release(move || {
            cb.fetch_add(1, Ordering::AcqRel);
        })
        .build()
}

#[test]
fn lru_eviction_respects_frame_count_byte_budgets_and_recency() {
    let mib = 1024 * 1024u64;
    let released = Arc::new(AtomicUsize::new(0));
    let cache = FrameRingCache::new(FrameBudget::new(4, 24 * mib));

    // Insert three 8 MiB frames (total 24 MiB == max_bytes).
    for i in 0..3 {
        let f = make_frame(i as u64, 1, i, FrameMemory::gpu(8 * mib), &released);
        assert_eq!(cache.insert(FrameKey::from_raw(1, i), f), InsertOutcome::Cached { evicted: 0 });
    }
    assert_eq!(cache.stats().resident_frames, 3);
    assert_eq!(cache.stats().resident_memory.gpu_bytes, 24 * mib);
    assert_eq!(released.load(Ordering::Acquire), 0);

    // Promote frame 0 with get(); peek() on frame 1 must NOT promote frame 1.
    let hit0 = cache.get(FrameKey::from_raw(1, 0)).unwrap();
    drop(hit0);
    let peek1 = cache.peek(FrameKey::from_raw(1, 1)).unwrap();
    drop(peek1);

    // Inserting a fourth 8 MiB frame must evict frame 1 (least recently used), keeping 0, 2, 3.
    let f3 = make_frame(3, 1, 3, FrameMemory::gpu(8 * mib), &released);
    assert_eq!(cache.insert(FrameKey::from_raw(1, 3), f3), InsertOutcome::Cached { evicted: 1 });
    assert!(!cache.contains(FrameKey::from_raw(1, 1)));
    assert!(cache.contains(FrameKey::from_raw(1, 0)));
    assert!(cache.contains(FrameKey::from_raw(1, 2)));
    assert!(cache.contains(FrameKey::from_raw(1, 3)));
    assert_eq!(released.load(Ordering::Acquire), 1);

    // A single frame larger than max_bytes is rejected and released immediately.
    let huge = make_frame(99, 1, 99, FrameMemory::gpu(32 * mib), &released);
    assert_eq!(cache.insert(FrameKey::from_raw(1, 99), huge), InsertOutcome::RejectedOverBudget);
    assert_eq!(released.load(Ordering::Acquire), 2);
    assert_eq!(cache.stats().resident_frames, 3);

    // Separate CPU/GPU caps are enforced independently.
    let shrunk = cache.set_budget(FrameBudget::new(4, 64 * mib).with_max_gpu_bytes(16 * mib));
    assert_eq!(shrunk, 1);
    assert_eq!(cache.stats().resident_memory.gpu_bytes, 16 * mib);
    assert_eq!(released.load(Ordering::Acquire), 3);

    let cleared = cache.clear();
    assert_eq!(cleared, 2);
    assert_eq!(released.load(Ordering::Acquire), 5);
}

#[test]
fn eviction_callback_runs_outside_cache_lock_without_deadlock() {
    let cache = FrameRingCache::new(FrameBudget::new(1, 1024));
    let reentered = Arc::new(AtomicUsize::new(0));
    let cache_cb = cache.clone();
    let reentered_cb = Arc::clone(&reentered);

    let bytes = ByteFrame {
        width: 2,
        height: 2,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [vec![0u8; 16], Vec::new()],
    };
    let f0 = VideoFrame::builder_from_bytes(bytes, 1)
        .unwrap()
        .on_release(move || {
            // Re-entering cache.stats() inside on_release would deadlock if evicted under lock.
            let stats = cache_cb.stats();
            assert!(stats.resident_frames <= 1);
            reentered_cb.fetch_add(1, Ordering::AcqRel);
        })
        .build();
    assert_eq!(cache.insert(FrameKey::from_raw(1, 0), f0), InsertOutcome::Cached { evicted: 0 });

    let dummy = Arc::new(AtomicUsize::new(0));
    let f1 = make_frame(2, 1, 1, FrameMemory::cpu(16), &dummy);
    assert_eq!(cache.insert(FrameKey::from_raw(1, 1), f1), InsertOutcome::Cached { evicted: 1 });
    assert_eq!(reentered.load(Ordering::Acquire), 1);
}

#[test]
fn backpressure_preemption_cancellation_and_ticket_drop_accounting() {
    let mib = 1024 * 1024u64;
    let released = Arc::new(AtomicUsize::new(0));
    let cache = FrameRingCache::new(FrameBudget::new(8, 32 * mib).with_max_in_flight(2));

    let k1 = FrameKey::from_raw(1, 10);
    let k2 = FrameKey::from_raw(1, 11);
    let k3 = FrameKey::from_raw(1, 12);

    let t1 = match cache.acquire_decode(k1, DecodePriority::Neighbor, FrameMemory::gpu(8 * mib)) {
        AcquireOutcome::Admitted(t) => t,
        other => panic!("expected Admitted, got {other:?}"),
    };
    // Duplicate active key is deduplicated.
    assert!(matches!(
        cache.acquire_decode(k1, DecodePriority::Neighbor, FrameMemory::gpu(8 * mib)),
        AcquireOutcome::AlreadyInFlight
    ));
    let t2 = match cache.acquire_decode(k2, DecodePriority::CutNeighbor, FrameMemory::gpu(8 * mib))
    {
        AcquireOutcome::Admitted(t) => t,
        other => panic!("expected Admitted, got {other:?}"),
    };

    // At max_in_flight == 2, another Neighbor is backpressured without cancelling existing jobs.
    assert!(matches!(
        cache.acquire_decode(k3, DecodePriority::Neighbor, FrameMemory::gpu(8 * mib)),
        AcquireOutcome::Backpressured(BackpressureReason::InFlightFull)
    ));
    assert!(!t1.is_cancelled());
    assert!(!t2.is_cancelled());

    // A Playhead request while full signals cancellation on the lowest-priority ticket (t2).
    assert!(matches!(
        cache.acquire_decode(k3, DecodePriority::Playhead, FrameMemory::gpu(8 * mib)),
        AcquireOutcome::Backpressured(BackpressureReason::InFlightFull)
    ));
    assert!(t2.is_cancelled());
    assert!(!t1.is_cancelled());

    // Completing the cancelled ticket discards the decoded frame immediately and frees the slot.
    let stale_frame = make_frame(2, 1, 11, FrameMemory::gpu(8 * mib), &released);
    assert_eq!(cache.complete_decode(t2, stale_frame), CompleteOutcome::DiscardedCancelled);
    assert_eq!(released.load(Ordering::Acquire), 1);
    assert!(!cache.contains(k2));
    assert_eq!(cache.stats().in_flight, 1);
    assert_eq!(cache.stats().discarded_stale, 1);

    // Dropping t1 without completing releases its reservation deterministically.
    drop(t1);
    assert_eq!(cache.stats().in_flight, 0);
    assert_eq!(cache.stats().reserved_memory, FrameMemory::ZERO);

    // Memory reservation cap triggers MemoryBudgetFull.
    let big_a =
        match cache.acquire_decode(k1, DecodePriority::Playhead, FrameMemory::gpu(24 * mib)) {
            AcquireOutcome::Admitted(t) => t,
            other => panic!("expected Admitted, got {other:?}"),
        };
    assert!(matches!(
        cache.acquire_decode(k2, DecodePriority::Neighbor, FrameMemory::gpu(16 * mib)),
        AcquireOutcome::Backpressured(BackpressureReason::MemoryBudgetFull)
    ));
    drop(big_a);

    // Normal completion caches the frame and subsequent acquire_decode returns AlreadyCached.
    let t3 = match cache.acquire_decode(k3, DecodePriority::Playhead, FrameMemory::gpu(8 * mib)) {
        AcquireOutcome::Admitted(t) => t,
        other => panic!("expected Admitted, got {other:?}"),
    };
    let f3 = make_frame(3, 1, 12, FrameMemory::gpu(8 * mib), &released);
    assert_eq!(cache.complete_decode(t3, f3), CompleteOutcome::Cached { evicted: 0 });
    assert!(matches!(
        cache.acquire_decode(k3, DecodePriority::Playhead, FrameMemory::gpu(8 * mib)),
        AcquireOutcome::AlreadyCached(_)
    ));

    assert_eq!(cache.clear(), 1);
    assert_eq!(released.load(Ordering::Acquire), 2);
}

#[test]
fn multi_shot_scrubbing_keeps_memory_flat_and_warms_adjacent_clips() {
    let mib = 1024 * 1024u64;
    let clips = vec![
        TimelineClip::new(10, FrameIndex::new(0), FrameIndex::new(30), FrameIndex::new(100))
            .unwrap(),
        TimelineClip::new(20, FrameIndex::new(30), FrameIndex::new(60), FrameIndex::new(200))
            .unwrap(),
        TimelineClip::new(30, FrameIndex::new(60), FrameIndex::new(90), FrameIndex::new(300))
            .unwrap(),
        TimelineClip::new(40, FrameIndex::new(90), FrameIndex::new(120), FrameIndex::new(400))
            .unwrap(),
        TimelineClip::new(50, FrameIndex::new(120), FrameIndex::new(150), FrameIndex::new(500))
            .unwrap(),
    ];

    // 4K budget: max 8 frames, max 192 MiB (8 x 24 MiB), max 3 in-flight.
    let budget = FrameBudget::new(8, 192 * mib).with_max_in_flight(3);
    let cache = FrameRingCache::new(budget);
    let window = NeighborWindow::new(2, 4, 3);
    let released = Arc::new(AtomicUsize::new(0));
    let mut produced = 0usize;

    // Check cut-boundary planning at frame 28 (2 frames before cut from stream 10 -> stream 20).
    let plan = cache.plan_warmup(FrameIndex::new(28), ScrubDirection::Forward, &clips, window);
    assert_eq!(plan.active_stream, Some(10));
    assert_eq!(plan.playhead.unwrap().key, FrameKey::from_raw(10, 128));
    assert_eq!(plan.playhead.unwrap().priority, DecodePriority::Playhead);
    assert!(plan.warm_streams.contains(&10));
    assert!(plan.warm_streams.contains(&20), "adjacent next clip must be warmed before cut");
    assert!(plan.warm_streams.len() <= 3);
    assert!(
        plan.desired_frames
            .iter()
            .any(|r| r.key == FrameKey::from_raw(20, 200) && r.priority == DecodePriority::CutNeighbor),
        "frames across the cut boundary must be scheduled as CutNeighbor"
    );

    // Continuous back-and-forth scrubbing across all 5 shots (240 scrub positions).
    let mut in_flight: Vec<DecodeTicket> = Vec::new();
    let mut pos = 0i64;
    let mut step = 3i64;
    for iter in 0..240usize {
        let dir = ScrubDirection::from_delta(step);
        let plan = cache.plan_warmup(FrameIndex::new(pos), dir, &clips, window);
        assert!(plan.warm_streams.len() <= window.max_warm_streams);

        // Retire any cancelled in-flight tickets immediately as workers notice cancellation.
        let mut still_running = Vec::new();
        for ticket in in_flight.drain(..) {
            if ticket.is_cancelled() {
                // Simulate a worker that finished right as seek cancelled it -> must discard.
                produced += 1;
                let frame = make_frame(
                    produced as u64,
                    ticket.key().stream_id,
                    ticket.key().frame.get(),
                    FrameMemory::gpu(24 * mib),
                    &released,
                );
                assert_eq!(cache.complete_decode(ticket, frame), CompleteOutcome::DiscardedCancelled);
            } else {
                still_running.push(ticket);
            }
        }
        in_flight = still_running;

        // Evict cold streams that drifted far away from the playhead.
        for cold in &plan.cold_streams {
            let evicted = cache.evict_stream(*cold);
            assert!(evicted <= budget.max_frames);
        }

        // Complete one running job if any, then admit missing frames under backpressure.
        if let Some(ticket) = in_flight.pop() {
            produced += 1;
            let frame = make_frame(
                produced as u64,
                ticket.key().stream_id,
                ticket.key().frame.get(),
                FrameMemory::gpu(24 * mib),
                &released,
            );
            let outcome = cache.complete_decode(ticket, frame);
            assert!(matches!(outcome, CompleteOutcome::Cached { .. }));
        }

        for req in &plan.missing_frames {
            match cache.acquire_decode(req.key, req.priority, FrameMemory::gpu(24 * mib)) {
                AcquireOutcome::Admitted(ticket) => in_flight.push(ticket),
                AcquireOutcome::Backpressured(_) => break,
                AcquireOutcome::AlreadyCached(_) | AcquireOutcome::AlreadyInFlight => {}
            }
        }

        // Strict flat-memory invariants on EVERY single scrub step.
        let stats = cache.stats();
        assert!(
            stats.resident_frames <= budget.max_frames,
            "iter {iter}: resident frames {} exceeded cap {}",
            stats.resident_frames,
            budget.max_frames
        );
        assert!(
            stats.resident_memory.total_bytes() <= budget.max_bytes,
            "iter {iter}: resident bytes {} exceeded cap {}",
            stats.resident_memory.total_bytes(),
            budget.max_bytes
        );
        assert!(
            stats.in_flight <= budget.max_in_flight,
            "iter {iter}: in-flight {} exceeded cap {}",
            stats.in_flight,
            budget.max_in_flight
        );

        // Bounce back and forth across the 150-frame multi-shot timeline.
        pos += step;
        if pos >= 145 {
            step = -4;
        } else if pos <= 4 {
            step = 3;
        }
    }

    // Drain remaining tickets and clear cache -> zero leaked frames!
    drop(in_flight);
    assert!(cache.clear() <= budget.max_frames);
    let final_stats = cache.stats();
    assert_eq!(final_stats.resident_frames, 0);
    assert_eq!(final_stats.resident_memory, FrameMemory::ZERO);
    assert_eq!(final_stats.in_flight, 0);
    assert_eq!(final_stats.reserved_memory, FrameMemory::ZERO);
    assert_eq!(
        released.load(Ordering::Acquire),
        produced,
        "every produced VideoFrame must fire on_release exactly once with zero leaks"
    );
    assert!(final_stats.evictions > 0);
    assert!(final_stats.cancellations > 0);
}

#[test]
fn warmup_plan_and_timeline_clip_guard_extreme_windows_negative_preroll_and_inverted_bounds() {
    let cap = super::warmup::MAX_WARMUP_WINDOW_FRAMES as i64;
    let clips = [
        TimelineClip::new(1, FrameIndex::new(-cap - 2), FrameIndex::new(-cap + 1), FrameIndex::ZERO)
            .unwrap(),
        TimelineClip::new(2, FrameIndex::ZERO, FrameIndex::new(1), FrameIndex::new(10)).unwrap(),
        TimelineClip::new(3, FrameIndex::new(cap - 1), FrameIndex::new(cap + 3), FrameIndex::new(20))
            .unwrap(),
    ];
    let fwd = super::warmup::build_warmup_plan(
        FrameIndex::ZERO,
        ScrubDirection::Forward,
        &clips,
        NeighborWindow::new(usize::MAX, usize::MAX, 4),
    );
    let fwd_frames: Vec<i64> = fwd.desired_frames.iter().map(|r| r.timeline_frame.get()).collect();
    assert_eq!(fwd_frames, vec![0, cap - 1, cap, -cap]);

    let bwd = super::warmup::build_warmup_plan(
        FrameIndex::ZERO,
        ScrubDirection::Backward,
        &clips,
        NeighborWindow::new(usize::MAX, usize::MAX, 4),
    );
    let bwd_frames: Vec<i64> = bwd.desired_frames.iter().map(|r| r.timeline_frame.get()).collect();
    assert_eq!(bwd_frames, vec![0, cap - 1, -cap, cap]);

    // Exact i128 offsets across negative pre-roll and clamping at i64 bounds.
    let full_span = TimelineClip {
        stream_id: 1,
        timeline_start: FrameIndex::new(i64::MIN),
        timeline_end: FrameIndex::new(i64::MAX),
        source_start: FrameIndex::new(i64::MIN + 5),
    };
    assert_eq!(full_span.source_frame(FrameIndex::new(10)), Some(FrameIndex::new(15)));
    assert_eq!(full_span.source_frame(FrameIndex::new(i64::MAX - 1)), Some(FrameIndex::new(i64::MAX)));
    assert_eq!(full_span.source_frame(FrameIndex::new(i64::MAX)), None);
    assert_eq!(full_span.len(), u64::MAX);

    let shifted = TimelineClip { source_start: FrameIndex::new(-100), ..full_span };
    assert_eq!(shifted.source_frame(FrameIndex::new(10)), Some(FrameIndex::new(i64::MAX - 89)));

    // Inverted and empty struct literals yield zero length.
    for (start, end) in [(10, 5), (10, 10), (i64::MAX, i64::MIN)] {
        let clip = TimelineClip {
            stream_id: 2,
            timeline_start: FrameIndex::new(start),
            timeline_end: FrameIndex::new(end),
            source_start: FrameIndex::ZERO,
        };
        assert_eq!(clip.len(), 0);
        assert!(clip.is_empty());
        assert_eq!(clip.source_frame(FrameIndex::new(7)), None);
    }

    // Exact i128 distances break ties properly when adjacent clips sit beyond i64::MAX frames away.
    let next_clips = [
        TimelineClip::new(20, FrameIndex::new(100), FrameIndex::new(110), FrameIndex::ZERO).unwrap(),
        TimelineClip::new(10, FrameIndex::new(10), FrameIndex::new(20), FrameIndex::ZERO).unwrap(),
    ];
    let next_plan = super::warmup::build_warmup_plan(
        FrameIndex::new(i64::MIN + 1),
        ScrubDirection::Forward,
        &next_clips,
        NeighborWindow::new(0, 0, 1),
    );
    assert_eq!(next_plan.warm_streams, vec![10]);

    let prev_clips = [
        TimelineClip::new(40, FrameIndex::new(-110), FrameIndex::new(-100), FrameIndex::ZERO).unwrap(),
        TimelineClip::new(30, FrameIndex::new(-20), FrameIndex::new(-10), FrameIndex::ZERO).unwrap(),
    ];
    let prev_plan = super::warmup::build_warmup_plan(
        FrameIndex::new(i64::MAX),
        ScrubDirection::Backward,
        &prev_clips,
        NeighborWindow::new(0, 0, 1),
    );
    assert_eq!(prev_plan.warm_streams, vec![30]);
}