use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use rune_core::machine::Effects;

use super::scan::{scan_apng_ends, scan_gif_ends, scan_webp_ends};
use super::stream::{
    BeginDecision, FinishOutcome, PendingTarget, Phase, SelectedFrame, SlotEffect, SlotEvent,
    SlotState, Snapshot, StreamMotion, is_strictly_between,
};
use super::worker::{self, CONTENDED_TURN_FRAMES, FrameCursor, FrameSource, MAX_DECODERS, MAX_DECODER_BYTES, WorkerCmd, WorkerEngine};
use super::{Kind, Motion};
use crate::pixels::{Backing, ImageAtlas};
use crate::{ImageCache, ImageError, ImageLimits, Mip, mip_chain_eager};

fn solid_mips(rgba: [u8; 4]) -> Arc<[Mip]> {
    Arc::from(mip_chain_eager(4, 4, &rgba.repeat(16)).unwrap())
}

fn make_test_stream(frames: usize) -> Arc<StreamMotion> {
    let ends: Vec<f64> = (1..=frames).map(|i| i as f64 * 0.1).collect();
    StreamMotion::new(
        Kind::Gif,
        Arc::from(&b"GIF89a"[..]),
        None,
        ImageLimits::new().with_stream_animations_over(0),
        None,
        ends,
        None,
    )
}

fn encode_solid_gif(w: u32, h: u32, frames: &[([u8; 4], u32)]) -> Vec<u8> {
    let conv: Vec<([u8; 4], u16)> = frames.iter().map(|&(c, d)| (c, d as u16)).collect();
    crate::test_fixtures::encode_gif_solid_frames(w as u16, h as u16, &conv, true)
}

fn encode_solid_apng(w: u32, h: u32, frames: &[([u8; 4], u16, u16)]) -> Vec<u8> {
    let rects: Vec<_> = frames.iter().map(|&(c, n, d)| (0, 0, w, h, c, n, d, 0, 0)).collect();
    encode_rect_apng(w, h, &rects)
}

/// Synthetic frame source for deterministic `WorkerEngine` tests (no threads, no clocks).
#[derive(Clone)]
enum MockRule {
    Ok { total: usize },
    FailAt(usize),
    PanicAt(usize),
    PanicOnOpen,
}

struct MockSource {
    rules: Mutex<std::collections::HashMap<u64, MockRule>>,
    opens: Arc<AtomicUsize>,
    decoded_raw: Arc<AtomicUsize>,
    finished_mips: Arc<AtomicUsize>,
    /// `FrameCursor::retained_bytes` of the cursors opened from now on.
    retained: Arc<AtomicUsize>,
}

impl MockSource {
    fn new() -> Self {
        Self {
            rules: Mutex::new(std::collections::HashMap::new()),
            opens: Arc::new(AtomicUsize::new(0)),
            decoded_raw: Arc::new(AtomicUsize::new(0)),
            finished_mips: Arc::new(AtomicUsize::new(0)),
            retained: Arc::new(AtomicUsize::new(4 * 4 * 4 * 2)),
        }
    }

    fn set(&self, stream: &StreamMotion, rule: MockRule) {
        self.rules.lock().unwrap().insert(stream.id, rule);
    }
}

struct MockCursor {
    rule: MockRule,
    idx: usize,
    decoded_raw: Arc<AtomicUsize>,
    finished_mips: Arc<AtomicUsize>,
    retained: usize,
}

impl FrameCursor for MockCursor {
    type RawFrame = usize;

    fn next_raw(&mut self) -> Result<Option<Self::RawFrame>, ImageError> {
        let cur = self.idx;
        match self.rule {
            MockRule::Ok { total } => {
                if cur >= total { return Ok(None); }
                self.idx += 1;
                self.decoded_raw.fetch_add(1, Ordering::SeqCst);
                Ok(Some(cur))
            }
            MockRule::FailAt(at) => {
                if cur == at { return Err(ImageError(format!("corrupt frame {at}"))); }
                self.idx += 1;
                self.decoded_raw.fetch_add(1, Ordering::SeqCst);
                Ok(Some(cur))
            }
            MockRule::PanicAt(at) => {
                if cur == at { panic!("mock codec panic at {at}"); }
                self.idx += 1;
                self.decoded_raw.fetch_add(1, Ordering::SeqCst);
                Ok(Some(cur))
            }
            MockRule::PanicOnOpen => unreachable!(),
        }
    }

    fn finish_raw(&self, _stream: &StreamMotion, raw: Self::RawFrame) -> Result<Arc<[Mip]>, ImageError> {
        self.finished_mips.fetch_add(1, Ordering::SeqCst);
        Ok(solid_mips([(raw * 17) as u8, 100, 200, 255]))
    }

    fn retained_bytes(&self) -> usize {
        self.retained
    }
}

impl FrameSource for MockSource {
    type Cursor = MockCursor;

    fn open(&self, stream: &StreamMotion) -> Result<Self::Cursor, ImageError> {
        self.opens.fetch_add(1, Ordering::SeqCst);
        let rule = self.rules.lock().unwrap().get(&stream.id).cloned().unwrap_or(MockRule::Ok { total: 16 });
        if matches!(rule, MockRule::PanicOnOpen) {
            panic!("mock codec panic on open");
        }
        Ok(MockCursor {
            rule,
            idx: 0,
            decoded_raw: Arc::clone(&self.decoded_raw),
            finished_mips: Arc::clone(&self.finished_mips),
            retained: self.retained.load(Ordering::SeqCst),
        })
    }
}

// --- Part A: Pure slot state machine transitions (zero threads, zero clocks) ---

#[test]
fn slot_request_begin_finish_happy_path_and_silent_prefetch() {
    let mut slot = SlotState::new(6);
    assert_eq!(slot.phase(), Phase::Idle);
    // Silent prefetch enqueues once.
    assert_eq!(slot.step(SlotEvent::Request { target: 1, wake: false }), Effects::one(SlotEffect::Enqueue { generation: 0 }));
    assert_eq!(slot.phase(), Phase::Requested { target: 1, wake: false });
    // Duplicate request does not enqueue again; wake upgrades false -> true.
    assert_eq!(slot.step(SlotEvent::Request { target: 1, wake: true }), Effects::none());
    assert_eq!(slot.phase(), Phase::Requested { target: 1, wake: true });
    // Worker begins and finishes -> notifies because wake was true.
    assert_eq!(slot.begin(0), BeginDecision::Decode { target: 1 });
    assert_eq!(slot.phase(), Phase::Decoding { target: 1, wake: true, pending: None });
    let fx = slot.step(SlotEvent::Finish {
        generation: 0,
        outcome: FinishOutcome::Frame { index: 1, mips: solid_mips([1, 0, 0, 255]), reached_target: true },
    });
    assert_eq!(fx, Effects::one(SlotEffect::Notify));
    assert_eq!(slot.phase(), Phase::Idle);
    assert_eq!(slot.held_indices(), (None, Some(1)));

    // Silent prefetch for frame 2 finishes with zero wake notification.
    assert_eq!(slot.step(SlotEvent::Request { target: 2, wake: false }), Effects::one(SlotEffect::Enqueue { generation: 0 }));
    assert_eq!(slot.begin(0), BeginDecision::Decode { target: 2 });
    let fx2 = slot.step(SlotEvent::Finish {
        generation: 0,
        outcome: FinishOutcome::Frame { index: 2, mips: solid_mips([2, 0, 0, 255]), reached_target: true },
    });
    assert_eq!(fx2, Effects::none(), "background prefetch must not wake window early");
    assert_eq!(slot.held_indices(), (None, Some(2)));
}

#[test]
fn slot_stale_finish_after_trim_cannot_revive_frames_or_clear_newer_wake() {
    let mut slot = SlotState::new(6);
    let _ = slot.step(SlotEvent::Request { target: 1, wake: false });
    assert_eq!(slot.begin(0), BeginDecision::Decode { target: 1 });

    // Trim bumps generation to 1 and asks worker to release < 1.
    assert_eq!(slot.step(SlotEvent::Trim), Effects::one(SlotEffect::Release { before_generation: 1 }));
    assert_eq!(slot.generation(), 1);
    assert_eq!(slot.phase(), Phase::Idle);
    assert_eq!(slot.held_indices(), (None, None));

    // Newer request arrives at generation 1 with wake = true.
    assert_eq!(slot.step(SlotEvent::Request { target: 2, wake: true }), Effects::one(SlotEffect::Enqueue { generation: 1 }));
    assert_eq!(slot.phase(), Phase::Requested { target: 2, wake: true });

    // Stale generation 0 finish arrives late: must NOT store frame 1 or touch generation 1's wake/phase.
    let fx = slot.step(SlotEvent::Finish {
        generation: 0,
        outcome: FinishOutcome::Frame { index: 1, mips: solid_mips([9, 9, 9, 255]), reached_target: true },
    });
    assert_eq!(fx, Effects::none());
    assert_eq!(slot.held_indices(), (None, None), "stale finish must not revive dropped frames");
    assert_eq!(slot.phase(), Phase::Requested { target: 2, wake: true }, "stale finish must not clear newer wake");
}

#[test]
fn slot_stale_begin_after_trim_is_skipped() {
    let mut slot = SlotState::new(6);
    let _ = slot.step(SlotEvent::Request { target: 1, wake: true });
    let _ = slot.step(SlotEvent::Trim);
    let _ = slot.step(SlotEvent::Request { target: 3, wake: true });
    assert_eq!(slot.begin(0), BeginDecision::Skip);
    assert_eq!(slot.phase(), Phase::Requested { target: 3, wake: true });
    assert_eq!(slot.begin(1), BeginDecision::Decode { target: 3 });
}

#[test]
fn slot_newer_target_during_decoding_requeues_and_notifies_when_intermediate() {
    let mut slot = SlotState::new(8);
    // Put frame 1 in shown.
    let _ = slot.step(SlotEvent::Request { target: 1, wake: false });
    assert_eq!(slot.begin(0), BeginDecision::Decode { target: 1 });
    let _ = slot.step(SlotEvent::Finish {
        generation: 0,
        outcome: FinishOutcome::Frame { index: 1, mips: solid_mips([1, 0, 0, 255]), reached_target: true },
    });
    let (sel, _) = slot.select(1, Some(2));
    assert!(matches!(sel, SelectedFrame::Streamed { index: 1, .. }));
    assert_eq!(slot.begin(0), BeginDecision::Decode { target: 2 });

    // Time jumps while frame 2 is decoding: paint asks for target 4 (wake = true).
    assert_eq!(slot.step(SlotEvent::Request { target: 4, wake: true }), Effects::none());
    assert_eq!(slot.phase(), Phase::Decoding {
        target: 2,
        wake: false,
        pending: Some(PendingTarget { target: 4, wake: true }),
    });

    // Frame 2 finishes: 2 lies strictly between shown(1) and pending(4), so Finish requeues 4 AND notifies.
    let fx = slot.step(SlotEvent::Finish {
        generation: 0,
        outcome: FinishOutcome::Frame { index: 2, mips: solid_mips([2, 0, 0, 255]), reached_target: true },
    });
    assert_eq!(fx, Effects::two(SlotEffect::Enqueue { generation: 0 }, SlotEffect::Notify));
    assert_eq!(slot.phase(), Phase::Requested { target: 4, wake: true });
}

#[test]
fn slot_paint_shows_late_frame_between_shown_and_target_including_wrap() {
    assert!(is_strictly_between(2, 4, 6, 10));
    assert!(!is_strictly_between(5, 3, 7, 10));
    assert!(is_strictly_between(8, 9, 2, 10));
    assert!(is_strictly_between(8, 1, 2, 10));
    assert!(!is_strictly_between(8, 5, 2, 10));

    let mut slot = SlotState::new(10);
    // Seed shown = 2, next = 4.
    let _ = slot.step(SlotEvent::Request { target: 2, wake: false });
    assert_eq!(slot.begin(0), BeginDecision::Decode { target: 2 });
    let _ = slot.step(SlotEvent::Finish {
        generation: 0,
        outcome: FinishOutcome::Frame { index: 2, mips: solid_mips([2, 0, 0, 255]), reached_target: true },
    });
    let _ = slot.select(2, Some(4));
    assert_eq!(slot.begin(0), BeginDecision::Decode { target: 4 });
    let _ = slot.step(SlotEvent::Finish {
        generation: 0,
        outcome: FinishOutcome::Frame { index: 4, mips: solid_mips([4, 0, 0, 255]), reached_target: true },
    });

    // Paint now wants 6: late frame 4 lies between 2 and 6, so paint promotes & shows 4 while requesting 6.
    let (sel, fx) = slot.select(6, Some(7));
    assert!(matches!(sel, SelectedFrame::Streamed { index: 4, .. }));
    assert_eq!(fx, Effects::one(SlotEffect::Enqueue { generation: 0 }));
    assert_eq!(slot.phase(), Phase::Requested { target: 6, wake: true });
    assert_eq!(slot.held_indices(), (Some(4), None));

    // If next holds a frame behind shown (3 while shown=4, target=7), do NOT regress to 3.
    assert_eq!(slot.begin(0), BeginDecision::Decode { target: 6 });
    let _ = slot.step(SlotEvent::Finish {
        generation: 0,
        outcome: FinishOutcome::Frame { index: 3, mips: solid_mips([3, 0, 0, 255]), reached_target: true },
    });
    let (sel2, _) = slot.select(7, Some(8));
    assert!(matches!(sel2, SelectedFrame::Streamed { index: 4, .. }), "must not jump backward to frame 3");
}

#[test]
fn slot_failure_records_index_and_clamps_playback_prefix() {
    let mut slot = SlotState::new(6);
    let _ = slot.step(SlotEvent::Request { target: 4, wake: true });
    assert_eq!(slot.begin(0), BeginDecision::Decode { target: 4 });
    let fx = slot.step(SlotEvent::Finish {
        generation: 0,
        outcome: FinishOutcome::Failed { failed_index: 3 },
    });
    assert_eq!(fx, Effects::one(SlotEffect::Notify));
    assert_eq!(slot.valid_frames(), 3);
    assert_eq!(slot.phase(), Phase::Idle);
    // Requesting frame 3 or beyond is ignored once clamped.
    assert_eq!(slot.step(SlotEvent::Request { target: 3, wake: true }), Effects::none());
    // Frame 1 failure clamps to 1 (frame 0 still).
    let _ = slot.step(SlotEvent::Request { target: 1, wake: true });
    assert_eq!(slot.begin(0), BeginDecision::Decode { target: 1 });
    let _ = slot.step(SlotEvent::Finish { generation: 0, outcome: FinishOutcome::Failed { failed_index: 1 } });
    assert_eq!(slot.valid_frames(), 1);
}

#[test]
fn slot_snapshot_or_fallback_covers_exact_held_and_trimmed() {
    let mut slot = SlotState::new(6);
    let _ = slot.step(SlotEvent::Request { target: 2, wake: false });
    assert_eq!(slot.begin(0), BeginDecision::Decode { target: 2 });
    let _ = slot.step(SlotEvent::Finish {
        generation: 0,
        outcome: FinishOutcome::Frame { index: 2, mips: solid_mips([2, 0, 0, 255]), reached_target: true },
    });
    let _ = slot.select(2, Some(3));
    assert_eq!(slot.begin(0), BeginDecision::Decode { target: 3 });
    let _ = slot.step(SlotEvent::Finish {
        generation: 0,
        outcome: FinishOutcome::Frame { index: 3, mips: solid_mips([3, 0, 0, 255]), reached_target: true },
    });
    assert!(matches!(slot.snapshot_or_fallback(2), Snapshot::Exact(_)));
    assert!(matches!(slot.snapshot_or_fallback(3), Snapshot::Exact(_)));
    assert!(matches!(slot.snapshot_or_fallback(1), Snapshot::Fallback { actual_frame: 2, mips: Some(_) }));
    let _ = slot.step(SlotEvent::Trim);
    assert!(matches!(slot.snapshot_or_fallback(2), Snapshot::Fallback { actual_frame: 0, mips: None }));
}

// --- Part B: Deterministic WorkerEngine command tests (zero threads, zero clocks) ---

#[test]
fn worker_solo_turn_goes_straight_to_target_skipping_intermediate_mips() {
    let source = MockSource::new();
    let stream = make_test_stream(12);
    source.set(&stream, MockRule::Ok { total: 12 });
    let opens = Arc::clone(&source.opens);
    let decoded_raw = Arc::clone(&source.decoded_raw);
    let finished_mips = Arc::clone(&source.finished_mips);
    let mut engine = WorkerEngine::new(source);

    let _ = stream.test_step(SlotEvent::Request { target: 10, wake: true });
    let mut requeued = Vec::new();
    engine.handle(WorkerCmd::Decode { stream: Arc::clone(&stream), generation: 0 }, || false, |c| requeued.push(c));

    assert!(requeued.is_empty(), "solo animation reaches target in one turn without requeue");
    assert_eq!(opens.load(Ordering::SeqCst), 1);
    assert_eq!(decoded_raw.load(Ordering::SeqCst), 11, "frames 0..=10 stepped through codec");
    assert_eq!(finished_mips.load(Ordering::SeqCst), 1, "only the target frame builds mips");
    assert_eq!(engine.decoder_next_index(stream.id), Some(11));
    let (_, _, phase, _, next) = stream.test_slot();
    assert_eq!(phase, Phase::Idle);
    assert_eq!(next, Some(10));
}

#[test]
fn worker_contended_turn_decodes_at_most_four_frames_then_requeues_behind_other() {
    let source = MockSource::new();
    let a = make_test_stream(12);
    let b = make_test_stream(4);
    source.set(&a, MockRule::Ok { total: 12 });
    source.set(&b, MockRule::Ok { total: 4 });
    let mut engine = WorkerEngine::new(source);

    let _ = a.test_step(SlotEvent::Request { target: 9, wake: true });
    let _ = b.test_step(SlotEvent::Request { target: 1, wake: true });
    let mut queue = VecDeque::from([
        WorkerCmd::Decode { stream: Arc::clone(&a), generation: 0 },
        WorkerCmd::Decode { stream: Arc::clone(&b), generation: 0 },
    ]);

    // Turn 1: A runs while B is waiting -> decodes exactly CONTENDED_TURN_FRAMES (4: 0..=3) and requeues.
    let cmd1 = queue.pop_front().unwrap();
    let has_waiters = !queue.is_empty();
    engine.handle(cmd1, || has_waiters, |c| queue.push_back(c));
    assert_eq!(engine.decoder_next_index(a.id), Some(CONTENDED_TURN_FRAMES));
    assert_eq!(a.test_slot().4, Some(CONTENDED_TURN_FRAMES - 1), "intermediate frame 3 delivered");
    assert_eq!(queue.len(), 2, "B is now at front, A requeued at back");

    // Turn 2: B runs next and finishes frame 1 immediately without waiting for A's full rewind.
    let cmd2 = queue.pop_front().unwrap();
    let has_waiters = !queue.is_empty();
    engine.handle(cmd2, || has_waiters, |c| queue.push_back(c));
    assert_eq!(b.test_slot().2, Phase::Idle);
    assert_eq!(b.test_slot().4, Some(1));

    // Turn 3: A is now alone -> goes straight from 4..=9 to target 9.
    let cmd3 = queue.pop_front().unwrap();
    let has_waiters = !queue.is_empty();
    engine.handle(cmd3, || has_waiters, |c| queue.push_back(c));
    assert!(queue.is_empty());
    assert_eq!(a.test_slot().2, Phase::Idle);
    assert_eq!(a.test_slot().4, Some(9));
}

#[test]
fn worker_rewind_reopens_decoder_when_target_is_behind_cursor() {
    let source = MockSource::new();
    let stream = make_test_stream(8);
    source.set(&stream, MockRule::Ok { total: 8 });
    let opens = Arc::clone(&source.opens);
    let mut engine = WorkerEngine::new(source);

    let _ = stream.test_step(SlotEvent::Request { target: 5, wake: false });
    engine.handle(WorkerCmd::Decode { stream: Arc::clone(&stream), generation: 0 }, || false, |_| {});
    assert_eq!(opens.load(Ordering::SeqCst), 1);
    assert_eq!(engine.decoder_next_index(stream.id), Some(6));

    let _ = stream.test_step(SlotEvent::Request { target: 2, wake: true });
    engine.handle(WorkerCmd::Decode { stream: Arc::clone(&stream), generation: 0 }, || false, |_| {});
    assert_eq!(opens.load(Ordering::SeqCst), 2, "rewind reopens cursor from frame 0");
    assert_eq!(engine.decoder_next_index(stream.id), Some(3));
    assert_eq!(stream.test_slot().4, Some(2));
}

#[test]
fn worker_trim_release_closes_older_decoder_but_never_closes_newer_request_decoder() {
    let source = MockSource::new();
    let stream = make_test_stream(6);
    source.set(&stream, MockRule::Ok { total: 6 });
    let mut engine = WorkerEngine::new(source);

    // Gen 0 decodes frame 1 -> decoder open at gen 0.
    let _ = stream.test_step(SlotEvent::Request { target: 1, wake: false });
    engine.handle(WorkerCmd::Decode { stream: Arc::clone(&stream), generation: 0 }, || false, |_| {});
    assert!(engine.has_decoder(stream.id));

    // Normal release closes gen 0 decoder.
    engine.handle(WorkerCmd::Release { id: stream.id, before_generation: 1 }, || false, |_| {});
    assert!(!engine.has_decoder(stream.id));

    // Now simulate out-of-order release: gen 0 opens, Trim bumps to gen 1, gen 1 decodes FIRST,
    // then the stale Release { before_generation: 1 } runs -> MUST keep gen 1's decoder open!
    let _ = stream.test_step(SlotEvent::Trim);
    let _ = stream.test_step(SlotEvent::Request { target: 2, wake: false });
    engine.handle(WorkerCmd::Decode { stream: Arc::clone(&stream), generation: 1 }, || false, |_| {});
    assert!(engine.has_decoder(stream.id));
    engine.handle(WorkerCmd::Release { id: stream.id, before_generation: 1 }, || false, |_| {});
    assert!(engine.has_decoder(stream.id), "stale release must never close a decoder used by generation 1");
}

#[test]
fn worker_decode_error_records_failed_index_and_drops_decoder() {
    let source = MockSource::new();
    let stream = make_test_stream(6);
    source.set(&stream, MockRule::FailAt(3));
    let mut engine = WorkerEngine::new(source);

    let _ = stream.test_step(SlotEvent::Request { target: 5, wake: true });
    engine.handle(WorkerCmd::Decode { stream: Arc::clone(&stream), generation: 0 }, || false, |_| {});
    assert!(!engine.has_decoder(stream.id));
    let (_, valid, phase, _, _) = stream.test_slot();
    assert_eq!(valid, 3, "failed frame index 3 clamps playback to 0..3");
    assert_eq!(phase, Phase::Idle);
}

#[test]
fn worker_codec_panic_fails_one_animation_and_worker_keeps_serving_others() {
    let source = MockSource::new();
    let panicky_frame = make_test_stream(6);
    let panicky_open = make_test_stream(6);
    let healthy = make_test_stream(6);
    source.set(&panicky_frame, MockRule::PanicAt(2));
    source.set(&panicky_open, MockRule::PanicOnOpen);
    source.set(&healthy, MockRule::Ok { total: 6 });
    let mut engine = WorkerEngine::new(source);

    let _ = panicky_frame.test_step(SlotEvent::Request { target: 4, wake: true });
    let _ = panicky_open.test_step(SlotEvent::Request { target: 2, wake: true });
    let _ = healthy.test_step(SlotEvent::Request { target: 3, wake: true });

    engine.handle(WorkerCmd::Decode { stream: Arc::clone(&panicky_frame), generation: 0 }, || false, |_| {});
    assert_eq!(panicky_frame.test_slot().1, 2);
    assert!(!engine.has_decoder(panicky_frame.id));

    engine.handle(WorkerCmd::Decode { stream: Arc::clone(&panicky_open), generation: 0 }, || false, |_| {});
    assert_eq!(panicky_open.test_slot().1, 1);
    assert!(!engine.has_decoder(panicky_open.id));

    engine.handle(WorkerCmd::Decode { stream: Arc::clone(&healthy), generation: 0 }, || false, |_| {});
    assert_eq!(healthy.test_slot().1, 6);
    assert_eq!(healthy.test_slot().4, Some(3), "healthy animation decodes cleanly after prior panics");
}

/// Asks for `target` on `stream` and runs its decode turn alone.
fn decode_to(engine: &mut WorkerEngine<MockSource>, stream: &Arc<StreamMotion>, target: usize) {
    let generation = stream.test_slot().0;
    let _ = stream.test_step(SlotEvent::Request { target, wake: false });
    engine.handle(WorkerCmd::Decode { stream: Arc::clone(stream), generation }, || false, |_| {});
    assert_eq!(stream.test_slot().4, Some(target));
}

#[test]
fn worker_decoders_stay_under_entry_cap_closing_least_recently_used() {
    let source = MockSource::new();
    let opens = Arc::clone(&source.opens);
    let mut engine = WorkerEngine::new(source);
    let streams: Vec<_> = (0..MAX_DECODERS + 8).map(|_| make_test_stream(16)).collect();

    for s in &streams[..MAX_DECODERS] {
        decode_to(&mut engine, s, 1);
    }
    assert_eq!(engine.decoder_load().0, MAX_DECODERS, "decoders up to the cap all stay open");
    // Stream 0 decodes again from its open cursor, so stream 1 is now the least recently used.
    decode_to(&mut engine, &streams[0], 3);
    assert_eq!(opens.load(Ordering::SeqCst), MAX_DECODERS, "advancing an open decoder doesn't reopen it");

    decode_to(&mut engine, &streams[MAX_DECODERS], 1);
    assert_eq!(engine.decoder_load().0, MAX_DECODERS);
    assert!(engine.has_decoder(streams[0].id), "recently used decoder survives");
    assert!(!engine.has_decoder(streams[1].id), "least recently used decoder closes");
    assert!(engine.has_decoder(streams[MAX_DECODERS].id));

    for (i, s) in streams.iter().enumerate().skip(MAX_DECODERS + 1) {
        decode_to(&mut engine, s, 1);
        assert!(engine.decoder_load().0 <= MAX_DECODERS, "stream {i}: {:?}", engine.decoder_load());
    }
    assert!(engine.has_decoder(streams[0].id));

    // An evicted animation still plays: its next turn reopens and rewinds the decoder.
    let opens_before = opens.load(Ordering::SeqCst);
    decode_to(&mut engine, &streams[1], 2);
    assert_eq!(opens.load(Ordering::SeqCst), opens_before + 1);
    assert_eq!(engine.decoder_next_index(streams[1].id), Some(3));
    assert!(engine.decoder_load().0 <= MAX_DECODERS);
}

#[test]
fn worker_decoders_stay_under_byte_cap_counting_decoded_canvases() {
    let source = MockSource::new();
    let retained = Arc::clone(&source.retained);
    let mut engine = WorkerEngine::new(source);
    let quarter = MAX_DECODER_BYTES / 4 + 1;
    retained.store(quarter, Ordering::SeqCst);
    let streams: Vec<_> = (0..6).map(|_| make_test_stream(16)).collect();

    for (i, s) in streams.iter().enumerate() {
        decode_to(&mut engine, s, 1);
        let (count, bytes) = engine.decoder_load();
        assert!(bytes <= MAX_DECODER_BYTES, "stream {i}: {bytes} bytes");
        assert_eq!(count, (i + 1).min(3), "three quarter-cap decoders fit, a fourth doesn't");
    }
    assert!(engine.has_decoder(streams[5].id) && engine.has_decoder(streams[4].id) && engine.has_decoder(streams[3].id));

    // A decoder bigger than the whole cap closes every other one and stays open alone.
    retained.store(MAX_DECODER_BYTES + 1, Ordering::SeqCst);
    let huge = make_test_stream(16);
    decode_to(&mut engine, &huge, 2);
    assert_eq!(engine.decoder_load(), (1, MAX_DECODER_BYTES + 1));
    assert!(engine.has_decoder(huge.id));
    decode_to(&mut engine, &huge, 4);
    assert_eq!(engine.decoder_next_index(huge.id), Some(5), "it keeps its cursor between turns");

    // Releasing and failing decoders return their bytes.
    retained.store(quarter, Ordering::SeqCst);
    decode_to(&mut engine, &streams[0], 5);
    assert_eq!(engine.decoder_load(), (1, quarter), "the oversized decoder closes for a new one");
    engine.handle(WorkerCmd::Release { id: streams[0].id, before_generation: u64::MAX }, || false, |_| {});
    assert_eq!(engine.decoder_load(), (0, 0));
}

// --- Part C: Block scanners, ImageLimits policy, ImageAtlas trim, and Backing::Gpu ---

#[test]
fn container_scanners_match_decoded_frame_timings_and_handle_malformed_bytes() {
    // GIF: 0ms -> 100ms clamp, 10ms -> 100ms clamp, 50ms -> 50ms, 200ms -> 200ms.
    let gif = encode_solid_gif(4, 4, &[
        ([255, 0, 0, 255], 0),
        ([0, 255, 0, 255], 10),
        ([0, 0, 255, 255], 50),
        ([255, 255, 0, 255], 200),
    ]);
    let gif_ends = scan_gif_ends(&gif).expect("valid gif scan");
    assert_eq!(gif_ends.len(), 4);
    let want_gif = [0.1, 0.2, 0.25, 0.45];
    for (got, want) in gif_ends.iter().zip(want_gif) {
        assert!((got - want).abs() < 1e-9, "gif end {got} != {want}");
    }

    // APNG: 1/100s (10ms -> clamp 100ms), 5/100s (50ms), 1/5s (200ms), 3/0 (den 0 -> 3/100s = 30ms).
    let apng = encode_solid_apng(4, 4, &[
        ([255, 0, 0, 255], 1, 100),
        ([0, 255, 0, 255], 5, 100),
        ([0, 0, 255, 255], 1, 5),
        ([255, 255, 0, 255], 3, 0),
    ]);
    let apng_ends = scan_apng_ends(&apng).expect("valid apng scan");
    let want_apng = [0.1, 0.15, 0.35, 0.38];
    assert_eq!(apng_ends.len(), want_apng.len());
    for (got, want) in apng_ends.iter().zip(want_apng) {
        assert!((got - want).abs() < 1e-9, "apng end {got} != {want}");
    }

    // Synthetic RIFF WebP with two ANMF chunks (10 ms -> 100 ms clamp, 250 ms -> 250 ms).
    let mut webp = b"RIFF\0\0\0\0WEBP".to_vec();
    let push_anmf = |out: &mut Vec<u8>, dur_ms: u32| {
        out.extend_from_slice(b"ANMF");
        out.extend_from_slice(&17u32.to_le_bytes()); // odd length exercises padding byte
        let mut body = vec![0u8; 17];
        let d = dur_ms.to_le_bytes();
        body[12..15].copy_from_slice(&d[..3]);
        out.extend_from_slice(&body);
        out.push(0); // RIFF even-byte padding
    };
    push_anmf(&mut webp, 10);
    push_anmf(&mut webp, 250);
    let webp_ends = scan_webp_ends(&webp).expect("valid webp scan");
    assert_eq!(webp_ends.len(), 2);
    assert!((webp_ends[0] - 0.1).abs() < 1e-9);
    assert!((webp_ends[1] - 0.35).abs() < 1e-9);

    // Malformed / truncated bytes never panic.
    for bad in [&[][..], b"GIF89a", b"GIF89a\x01\x00\x01\x00\xff\x00\x00", b"RIFF\x00\x00\x00\x00WEBPANMF\xff\xff\xff\xff", b"\x89PNG\r\n\x1a\n\xff\xff\xff\xff\x66\x63\x54\x4c"] {
        let _ = scan_gif_ends(bad);
        let _ = scan_webp_ends(bad);
        let _ = scan_apng_ends(bad);
    }
}

#[test]
fn streaming_threshold_controls_eager_vs_streamed_for_full_and_scaled_loads() {
    let cache = ImageCache::new(Arc::new(|| {}));
    let gif = encode_solid_gif(128, 64, &[
        ([255, 0, 0, 255], 100),
        ([0, 255, 0, 255], 100),
        ([0, 0, 255, 255], 100),
        ([255, 255, 0, 255], 100),
    ]);

    // 1. Default load() stays eager at full resolution.
    let eager_full = cache.load(gif.clone());
    assert_eq!(eager_full.wait(), Ok([128, 64]));
    let m = eager_full.decoded().unwrap().unwrap().motion.as_ref().unwrap();
    assert!(!m.is_stream());
    assert_eq!(m.eager_frames().unwrap().len(), 3);

    // 2. Default load_scaled() remains frame 0 still.
    let still_scaled = cache.load_scaled(gif.clone(), 16.0, 2.0);
    assert_eq!(still_scaled.wait(), Ok([32, 16]));
    assert!(still_scaled.decoded().unwrap().unwrap().motion.is_none());

    // 3. load_scaled_with_limits with 4 MiB threshold keeps small scaled animation eager (32x16x4 << 4 MiB).
    let eager_scaled = cache.load_scaled_with_limits(
        gif.clone(),
        16.0,
        2.0,
        ImageLimits::new().with_stream_animations_over(4 * 1024 * 1024),
    );
    assert_eq!(eager_scaled.wait(), Ok([32, 16]));
    assert!(!Arc::ptr_eq(eager_scaled.state(), still_scaled.state()), "streaming threshold isolates cache keys");
    let m_es = eager_scaled.decoded().unwrap().unwrap().motion.as_ref().expect("scaled animation enabled");
    assert!(!m_es.is_stream(), "small scaled animation fits under 4 MiB threshold and stays eager");
    assert_eq!(m_es.eager_frames().unwrap().len(), 3);

    // 4. load_scaled_with_limits with 0-byte threshold streams at [32, 16].
    let streamed_scaled = cache.load_scaled_with_limits(
        gif.clone(),
        16.0,
        2.0,
        ImageLimits::new().with_stream_animations_over(0),
    );
    assert_eq!(streamed_scaled.wait(), Ok([32, 16]));
    assert!(!Arc::ptr_eq(streamed_scaled.state(), eager_scaled.state()));
    assert!(streamed_scaled.decoded().unwrap().unwrap().motion.as_ref().unwrap().is_stream());
    assert!(streamed_scaled.is_animated());
    let base_bytes = streamed_scaled.decoded_bytes();
    assert!(base_bytes >= gif.len(), "streamed decoded_bytes includes retained encoded bytes");
    assert!(base_bytes < eager_full.decoded_bytes(), "streamed scaled GIF uses far fewer bytes than full eager GIF");

    // 5. load_with_limits with 0-byte threshold streams at full [128, 64].
    let streamed_full = cache.load_with_limits(gif.clone(), ImageLimits::new().with_stream_animations_over(0));
    assert_eq!(streamed_full.wait(), Ok([128, 64]));
    assert!(!Arc::ptr_eq(streamed_full.state(), eager_full.state()));
    assert!(streamed_full.decoded().unwrap().unwrap().motion.as_ref().unwrap().is_stream());

    // 6. Drive real playback of streamed_scaled through ImageAtlas and verify frames 0, 1, 2 pixels!
    let (wake_tx, wake_rx) = mpsc::channel();
    let wake = rune_core::live::Wake::new(Arc::new(move || { wake_tx.send(()).ok(); }));
    let _sub = streamed_scaled.pixels().source.subscribe(&wake);
    let mut atlas = ImageAtlas::default();

    let read_top_left = |atlas: &ImageAtlas, placed: crate::pixels::Placed| -> [u8; 4] {
        let page = &atlas.pages[placed.page];
        let off = ((placed.rect[1] * page.width + placed.rect[0]) * 4) as usize;
        page.data()[off..off + 4].try_into().unwrap()
    };

    // t = 0.0 -> frame 0 (red), prefetches frame 1.
    let (p0, next0) = atlas.place_at(streamed_scaled.pixels(), [32.0, 16.0], Some(0.0)).unwrap();
    assert_eq!(next0, Some(0.1));
    assert_eq!(read_top_left(&atlas, p0), [255, 0, 0, 255]);

    // Jump to t = 0.15 (frame 1: green). If prefetch wasn't ready yet, wake arrives when worker finishes.
    let mut got_green = false;
    for _ in 0..4 {
        wake.take_visible();
        while wake_rx.try_recv().is_ok() {}
        let (p, _) = atlas.place_at(streamed_scaled.pixels(), [32.0, 16.0], Some(0.15)).unwrap();
        if read_top_left(&atlas, p) == [0, 255, 0, 255] {
            got_green = true;
            break;
        }
        wake_rx.recv_timeout(Duration::from_secs(5)).expect("worker wakes window for frame 1");
    }
    assert!(got_green, "streamed scaled GIF must display frame 1 (green) at t=0.15");

    // Jump to t = 0.25 (frame 2: blue).
    let mut got_blue = false;
    for _ in 0..4 {
        wake.take_visible();
        while wake_rx.try_recv().is_ok() {}
        let (p, _) = atlas.place_at(streamed_scaled.pixels(), [32.0, 16.0], Some(0.25)).unwrap();
        if read_top_left(&atlas, p) == [0, 0, 255, 255] {
            got_blue = true;
            break;
        }
        wake_rx.recv_timeout(Duration::from_secs(5)).expect("worker wakes window for frame 2");
    }
    assert!(got_blue, "streamed scaled GIF must display frame 2 (blue) at t=0.25");

    // APNG also streams cleanly at scaled size.
    let apng = encode_solid_apng(64, 32, &[([200, 10, 10, 255], 100, 1000), ([10, 200, 10, 255], 100, 1000)]);
    let streamed_apng = cache.load_scaled_with_limits(apng, 16.0, 1.0, ImageLimits::new().with_stream_animations_over(0));
    assert_eq!(streamed_apng.wait(), Ok([16, 8]));
    assert!(streamed_apng.decoded().unwrap().unwrap().motion.as_ref().unwrap().is_stream());

    // Still PNG with stream_animations_over still decodes cleanly as a scaled still.
    let png = crate::test_fixtures::encode_png_solid(64, 32, [40, 80, 120, 255]);
    let still_png = cache.load_scaled_with_limits(png, 16.0, 1.0, ImageLimits::new().with_stream_animations_over(0));
    assert_eq!(still_png.wait(), Ok([16, 8]));
    assert!(still_png.decoded().unwrap().unwrap().motion.is_none());
}

#[test]
fn atlas_end_frame_rest_and_clear_trim_streamed_animations() {
    let cache = ImageCache::new(Arc::new(|| {}));
    // Large 1100x16 GIF lands on a standalone page (> IMAGE_ATLAS_SIZE) so end_frame evicts it when untouched.
    let gif_big = encode_solid_gif(1100, 16, &[([255, 0, 0, 255], 100), ([0, 255, 0, 255], 100)]);
    let img_big = cache.load_with_limits(gif_big, ImageLimits::new().with_stream_animations_over(0));
    assert_eq!(img_big.wait(), Ok([1100, 16]));
    let stream_big = match img_big.decoded().unwrap().unwrap().motion.as_deref().unwrap() {
        Motion::Stream(s) => Arc::clone(s),
        Motion::Eager(_) => panic!("expected stream"),
    };

    // Small 32x16 GIF lands on shelf page 0.
    let gif_small = encode_solid_gif(32, 16, &[([255, 0, 0, 255], 100), ([0, 255, 0, 255], 100)]);
    let img_small = cache.load_with_limits(gif_small, ImageLimits::new().with_stream_animations_over(0));
    assert_eq!(img_small.wait(), Ok([32, 16]));
    let stream_small = match img_small.decoded().unwrap().unwrap().motion.as_deref().unwrap() {
        Motion::Stream(s) => Arc::clone(s),
        Motion::Eager(_) => panic!("expected stream"),
    };

    let mut atlas = ImageAtlas::default();
    // Place small on page 0 and big on standalone page 1.
    let _ = atlas.place_at(img_small.pixels(), [32.0, 16.0], Some(0.0)).unwrap();
    let _ = atlas.place_at(img_big.pixels(), [1100.0, 16.0], Some(0.0)).unwrap();
    atlas.end_frame();

    // Draw only small until page 1 (big) expires past UNSHOWN_GRACE_FRAMES -> end_frame evicts & trims big.
    let gen_big_before = stream_big.test_slot().0;
    for _ in 0..crate::atlas::UNSHOWN_GRACE_FRAMES {
        let _ = atlas.place_at(img_small.pixels(), [32.0, 16.0], Some(0.05)).unwrap();
        atlas.end_frame();
    }
    assert_eq!(stream_big.test_slot().0, gen_big_before + 1, "end_frame must trim evicted animation after grace");
    assert_eq!((stream_big.test_slot().3, stream_big.test_slot().4), (None, None));

    // Frame 2: draw nothing -> small stays cached on page 0 until rest().
    let gen_small_before = stream_small.test_slot().0;
    atlas.end_frame();
    atlas.rest();
    assert_eq!(stream_small.test_slot().0, gen_small_before + 1, "rest must trim unshown animation");
    assert_eq!((stream_small.test_slot().3, stream_small.test_slot().4), (None, None));

    // Re-place small, then clear() must trim it.
    let _ = atlas.place_at(img_small.pixels(), [32.0, 16.0], Some(1.0)).unwrap();
    let gen_before_clear = stream_small.test_slot().0;
    assert!(atlas.clear());
    assert_eq!(stream_small.test_slot().0, gen_before_clear + 1, "clear must trim held animation");
}

#[test]
fn backing_gpu_snapshots_streamed_pending_write_and_falls_back_on_reconstruction() {
    let cache = ImageCache::new(Arc::new(|| {}));
    let gif = encode_solid_gif(16, 16, &[([255, 0, 0, 255], 100), ([0, 255, 0, 255], 100)]);
    let img = cache.load_with_limits(gif, ImageLimits::new().with_stream_animations_over(0));
    assert_eq!(img.wait(), Ok([16, 16]));
    let stream = match img.decoded().unwrap().unwrap().motion.as_deref().unwrap() {
        Motion::Stream(s) => Arc::clone(s),
        Motion::Eager(_) => panic!("expected stream"),
    };

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_c = Arc::clone(&wakes);
    let wake = rune_core::live::Wake::new(Arc::new(move || { wakes_c.fetch_add(1, Ordering::SeqCst); }));
    let _sub = img.pixels().source.subscribe(&wake);

    // Seed frame 1 (green) deterministically into the stream's `next` slot.
    let green_mips = Arc::from(mip_chain_eager(16, 16, &[0, 255, 0, 255].repeat(16 * 16)).unwrap());
    let _ = stream.test_step(SlotEvent::Request { target: 1, wake: false });
    assert_eq!(stream.begin(0), BeginDecision::Decode { target: 1 });
    let _ = stream.finish(0, FinishOutcome::Frame { index: 1, mips: green_mips, reached_target: true });

    let mut atlas = ImageAtlas::default();
    atlas.set_backing(Backing::Gpu);
    // First draw at t = 0.0 anchors start = 0.0; draw at t = 0.15 selects frame 1 (green).
    let _ = atlas.place_at(img.pixels(), [16.0, 16.0], Some(0.0)).unwrap();
    let (placed, _) = atlas.place_at(img.pixels(), [16.0, 16.0], Some(0.15)).unwrap();

    // Trim the stream BEFORE draining pending GPU uploads: pending write must keep its green snapshot!
    stream.trim();
    let mut uploaded_pending = Vec::new();
    atlas.drain_page_uploads(placed.page, false, |_, _, w, h, bytes| {
        uploaded_pending.push((w, h, bytes[..4].to_vec()));
    });
    assert_eq!(uploaded_pending, vec![(16, 16, vec![0, 255, 0, 255])], "pending write must hold its own Arc<[Mip]> snapshot");

    // Force full reconstruction (texture resize / wake / device loss) while stream is trimmed:
    // must fall back to frame 0 (red) and wake pixels.source for a redraw!
    let wakes_before = wakes.load(Ordering::SeqCst);
    let mut uploaded_full = Vec::new();
    atlas.drain_page_uploads(placed.page, true, |_, _, w, h, bytes| {
        uploaded_full.push((w, h, bytes[..4].to_vec()));
    });
    assert_eq!(uploaded_full, vec![(16, 16, vec![255, 0, 0, 255])], "trimmed slot reconstructs from frame 0 fallback");
    assert!(wakes.load(Ordering::SeqCst) > wakes_before, "fallback reconstruction must request a redraw via pixels.source");

    // read_page_rgba also reconstructs cleanly without panicking or leaving the slot blank.
    let page_rgba = atlas.read_page_rgba(placed.page);
    let off = ((placed.rect[1] * atlas.pages[placed.page].width + placed.rect[0]) * 4) as usize;
    assert_eq!(&page_rgba[off..off + 4], &[255, 0, 0, 255]);
}

// --- Part C: worker spawn failure ---

#[test]
fn worker_stop_takes_its_queue_before_dropping_it() {
    // Dropping the last `Arc<StreamMotion>` takes the worker lock through
    // `StreamMotion::drop`'s `release_if_running`, so commands dropped while the lock is held
    // deadlock the whole image worker. Stopping the worker must hand the queue back instead.
    let stream = make_test_stream(3);
    let lock = worker::test_running_queue(vec![
        WorkerCmd::Decode { stream: Arc::clone(&stream), generation: 0 },
        WorkerCmd::Release { id: stream.id, before_generation: 0 },
    ]);
    let abandoned = worker::stop_and_take(&lock);
    assert_eq!(lock.lock().unwrap().test_state(), (0, false), "the queue is drained and the worker stopped");
    assert!(lock.try_lock().is_ok(), "the lock is free while the abandoned commands are alive");
    drop(abandoned);
    // Dropping the stream afterwards unqueues nothing: the worker is already stopped.
    drop(stream);
    assert_eq!(lock.lock().unwrap().test_state(), (0, false));
}

fn encode_rect_apng(cw: u32, ch: u32, frames: &[(u32, u32, u32, u32, [u8; 4], u16, u16, u8, u8)]) -> Vec<u8> {
    let push = crate::test_fixtures::push_png_chunk;
    let idat = |w: u32, h: u32, c: [u8; 4]| {
        let p = crate::test_fixtures::encode_png_solid(w, h, c);
        let (mut pos, mut out) = (8usize, Vec::new());
        while pos + 12 <= p.len() {
            let n = u32::from_be_bytes([p[pos], p[pos + 1], p[pos + 2], p[pos + 3]]) as usize;
            if &p[pos + 4..pos + 8] == b"IDAT" { out.extend_from_slice(&p[pos + 8..pos + 8 + n]); }
            pos += 12 + n;
        }
        out
    };
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = cw.to_be_bytes().to_vec();
    ihdr.extend_from_slice(&ch.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    push(&mut out, b"IHDR", &ihdr);
    let mut actl = (frames.len() as u32).to_be_bytes().to_vec();
    actl.extend_from_slice(&[0; 4]);
    push(&mut out, b"acTL", &actl);
    let mut seq = 0u32;
    for (i, &(x, y, fw, fh, rgba, num, den, disp, blend)) in frames.iter().enumerate() {
        let mut fc = Vec::with_capacity(26);
        for v in [seq, fw, fh, x, y] { fc.extend_from_slice(&v.to_be_bytes()); }
        fc.extend_from_slice(&num.to_be_bytes());
        fc.extend_from_slice(&den.to_be_bytes());
        fc.extend_from_slice(&[disp, blend]);
        push(&mut out, b"fcTL", &fc);
        seq += 1;
        let data = idat(fw, fh, rgba);
        if i == 0 {
            push(&mut out, b"IDAT", &data);
        } else {
            let mut fd = seq.to_be_bytes().to_vec();
            fd.extend_from_slice(&data);
            push(&mut out, b"fdAT", &fd);
            seq += 1;
        }
    }
    push(&mut out, b"IEND", &[]);
    out
}

#[test]
fn precheck_and_blend_over_reject_still_post_idat_and_match_edges() {
    let lim = ImageLimits::new();
    let still = crate::test_fixtures::encode_png_solid(2, 2, [9, 8, 7, 255]);
    assert!(!super::decode::has_png_actl(&still) && matches!(super::decode_first_frame_rgba(&still, lim), super::AnimatedFirstFrame::NotAnimated));
    let mut late = still[..still.len() - 12].to_vec();
    crate::test_fixtures::push_png_chunk(&mut late, b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]);
    crate::test_fixtures::push_png_chunk(&mut late, b"IEND", &[]);
    assert!(!super::decode::has_png_actl(&late) && matches!(super::decode_first_frame_rgba(&late, lim), super::AnimatedFirstFrame::NotAnimated));
    assert!(!super::decode::has_png_actl(b"\x89PNG\r\n\x1a\n\xff\xff\xff\xffacTL"));
    for (mut d, s, want) in [
        ([10, 20, 30, 255], [200, 100, 50, 0], [10, 20, 30, 255]),
        ([10, 20, 30, 128], [200, 100, 50, 255], [200, 100, 50, 255]),
        ([200, 100, 50, 0], [80, 160, 240, 128], [80, 160, 240, 128]),
        ([0, 0, 255, 255], [255, 0, 0, 128], [128, 0, 127, 255]),
        ([20, 40, 60, 127], [200, 150, 100, 128], [140, 114, 87, 191]),
    ] { super::frames::blend_over(&mut d, s); assert_eq!(d, want); }
}

#[test]
fn apng_lazy_previous_and_first_frame_only_parity() {
    let lim = ImageLimits::new();
    let collect = |data: Vec<u8>, l: ImageLimits| -> Vec<Vec<u8>> {
        let Ok(Some((it, ..))) = super::frames::ApngFrames::open(Arc::from(data), l, false) else { panic!("open"); };
        let mut out = Vec::new();
        for res in super::CodecFrames::Apng(it) { let Ok(f) = res else { panic!("frame"); }; out.push(f.rgba); }
        out
    };
    let (r, g, b, z) = ([255u8, 0, 0, 255], [0u8, 255, 0, 255], [0u8, 0, 255, 255], [0u8; 4]);
    fn at(buf: &[u8], w: usize, x: usize, y: usize) -> &[u8] { &buf[(y * w + x) * 4..(y * w + x) * 4 + 4] }
    let f0_prev = collect(encode_rect_apng(4, 4, &[(0, 0, 4, 4, r, 1, 10, 2, 0), (1, 1, 2, 2, g, 1, 10, 0, 1)]), lim);
    assert_eq!((at(&f0_prev[1], 4, 0, 0), at(&f0_prev[1], 4, 1, 1)), (&z[..], &g[..]));
    let sub = collect(encode_rect_apng(4, 4, &[(0, 0, 4, 4, r, 1, 10, 0, 0), (1, 1, 2, 2, g, 1, 10, 2, 0), (2, 2, 2, 2, b, 1, 10, 0, 0)]), lim);
    assert_eq!((at(&sub[1], 4, 1, 1), at(&sub[2], 4, 1, 1), at(&sub[2], 4, 2, 2)), (&g[..], &r[..], &b[..]));
    let bg_prev = collect(encode_rect_apng(4, 4, &[(0, 0, 4, 4, r, 1, 10, 1, 0), (1, 1, 2, 2, g, 1, 10, 2, 0), (2, 2, 2, 2, b, 1, 10, 0, 0)]), lim);
    assert_eq!((at(&bg_prev[2], 4, 1, 1), at(&bg_prev[2], 4, 2, 2)), (&z[..], &b[..]));
    let plain = encode_solid_apng(2, 2, &[(r, 1, 10), (g, 1, 10), (b, 1, 10)]);
    let all = collect(plain.clone(), lim);
    assert_eq!((all.len(), &all[0][..4], &all[2][..4]), (3, &r[..], &b[..]));
    let one = collect(plain, lim.with_first_frame_only(true));
    assert_eq!((one.len(), &one[0][..4]), (1, &r[..]));
    let dirty = encode_rect_apng(2, 2, &[(0, 0, 2, 2, [200, 100, 50, 0], 1, 10, 0, 1), (0, 0, 2, 2, g, 1, 10, 0, 0)]);
    assert_eq!(&collect(dirty.clone(), lim.with_first_frame_only(true))[0][..4], &z[..]);
    let super::AnimatedFirstFrame::Done(Ok((2, 2, first, _))) = super::decode_first_frame_rgba(&dirty, lim) else { panic!("first"); };
    assert_eq!(&first[..4], &z[..]);
    let src0 = encode_rect_apng(2, 2, &[(0, 0, 2, 2, [200, 100, 50, 0], 1, 10, 0, 0), (0, 0, 2, 2, g, 1, 10, 0, 0)]);
    assert_eq!(&collect(src0, lim.with_first_frame_only(true))[0][..4], &[200, 100, 50, 0]);
}

#[cfg(feature = "webp")]
#[test]
fn webp_precheck_and_first_frame_only_parity() {
    let lim = ImageLimits::new();
    let (g, b, z) = ([10u8, 200, 30, 255], [40u8, 50, 220, 255], [0u8, 0, 0, 0]);
    let still = crate::test_fixtures::encode_webp_rgba(2, 2, &g.repeat(4), None);
    let ext = crate::test_fixtures::encode_webp_rgba(2, 2, &g.repeat(4), Some(&[1, 2, 3, 4]));
    let mut short = b"RIFF\x15\x00\x00\x00WEBPVP8X\x0a\x00\x00\x00\x02".to_vec();
    short.resize(29, 0);
    for s in [&still[..], &ext[..], &short[..]] {
        assert!(!super::decode::has_vp8x_anim(s) && matches!(super::decode_first_frame_rgba(s, lim), super::AnimatedFirstFrame::NotAnimated));
    }
    let push_riff = |dst: &mut Vec<u8>, tag: &[u8; 4], p: &[u8]| {
        dst.extend_from_slice(tag); dst.extend_from_slice(&(p.len() as u32).to_le_bytes());
        dst.extend_from_slice(p); if p.len() % 2 == 1 { dst.push(0); }
    };
    let make = |f0: [u8; 4], fl0: u8| {
        let mut body = b"WEBP".to_vec();
        push_riff(&mut body, b"VP8X", &[0x12, 0, 0, 0, 1, 0, 0, 1, 0, 0]);
        push_riff(&mut body, b"ANIM", &[255, 0, 255, 255, 0, 0]);
        for (c, fl) in [(f0, fl0), (b, 0x02)] {
            let mut a = vec![0, 0, 0, 0, 0, 0, 1, 0, 0, 1, 0, 0, 100, 0, 0, fl];
            a.extend_from_slice(&crate::test_fixtures::encode_webp_rgba(2, 2, &c.repeat(4), None)[12..]);
            push_riff(&mut body, b"ANMF", &a);
        }
        let mut r = b"RIFF".to_vec(); r.extend_from_slice(&(body.len() as u32).to_le_bytes()); r.extend_from_slice(&body); r
    };
    let anim = make(g, 0x00);
    assert!(super::decode::has_vp8x_anim(&anim));
    let Ok(Some((it, ..))) = super::frames::WebPFrames::open(Arc::from(anim.clone()), lim, false) else { panic!("open"); };
    let mut it = super::CodecFrames::WebP(it);
    let (Some(Ok(f0)), Some(Ok(f1)), None) = (it.next(), it.next(), it.next()) else { panic!("frames"); };
    assert_eq!((&f0.rgba[..4], &f1.rgba[..4]), (&g[..], &b[..]));
    let super::AnimatedFirstFrame::Done(Ok((2, 2, fast, _))) = super::decode_first_frame_rgba(&anim, lim) else { panic!("fast"); };
    assert_eq!(fast, f0.rgba);
    let dirty = make([200, 100, 50, 0], 0x00);
    let Ok(Some((oit, ..))) = super::frames::WebPFrames::open(Arc::from(dirty.clone()), lim.with_first_frame_only(true), false) else { panic!("open1"); };
    let mut oit = super::CodecFrames::WebP(oit);
    let (Some(Ok(o0)), None) = (oit.next(), oit.next()) else { panic!("one"); };
    let super::AnimatedFirstFrame::Done(Ok((2, 2, dfast, _))) = super::decode_first_frame_rgba(&dirty, lim) else { panic!("dfast"); };
    assert_eq!((&o0.rgba[..4], &dfast[..4]), (&z[..], &z[..]));
}
