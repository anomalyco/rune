//! Shared, lazily-started `rune-anim` decoder thread for streamed animations.
//!
//! `image::Frames` decoders are `!Send`, so one dedicated background thread owns them,
//! processes decode/release commands in FIFO order, bounds each turn to at most
//! `CONTENDED_TURN_FRAMES` frames while other animations are waiting, isolates codec panics per
//! animation, keeps at most `MAX_DECODERS` decoders holding `MAX_DECODER_BYTES` open (closing
//! the least recently used), and exits after `IDLE_EXIT` with no queued work.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

// Decoder ids are internal `u64`s no input chooses: Fx hashing (`rune_core::HashMap`) skips
// SipHash on every decode turn's lookup.
use rune_core::HashMap;

use super::stream::{BeginDecision, FinishOutcome, SlotEffect, StreamMotion};
#[cfg(any(feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows))))]
use super::{CodecFrames, RawAnimFrame, decode_frame_mips, open_frames};
use crate::{ImageError, Mip};

/// Maximum frames decoded in one turn while another animation is waiting in the queue.
pub(crate) const CONTENDED_TURN_FRAMES: usize = 4;
/// Idle timeout before the shared `rune-anim` thread exits and drops all open decoders.
const IDLE_EXIT: Duration = Duration::from_secs(3);
/// Most decoders kept open at once; opening another closes the least recently used.
pub(crate) const MAX_DECODERS: usize = 32;
/// Most decoded canvas bytes open decoders hold at once; opening another closes the least
/// recently used until it fits. A decoder bigger than this alone stays open by itself, since
/// its animation can't play without it.
pub(crate) const MAX_DECODER_BYTES: usize = 64 * 1024 * 1024;
/// Full-canvas RGBA buffers a codec keeps between frames: the composited canvas, and the
/// previous one an APNG `dispose_op` restores.
#[cfg(any(feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows))))]
const CODEC_CANVASES: usize = 2;

/// Command sent to the `rune-anim` worker.
pub(crate) enum WorkerCmd {
    Decode { stream: Arc<StreamMotion>, generation: u64 },
    Release { id: u64, before_generation: u64 },
}

/// Abstract frame cursor so tests can drive [`WorkerEngine`] deterministically with synthetic
/// codecs (failures, panics, rewind counts) without sleeping or spawning threads.
pub(crate) trait FrameCursor {
    type RawFrame;
    fn next_raw(&mut self) -> Result<Option<Self::RawFrame>, ImageError>;
    fn finish_raw(&self, stream: &StreamMotion, raw: Self::RawFrame) -> Result<Arc<[Mip]>, ImageError>;
    /// Decoded bytes the codec holds between frames, counted against `MAX_DECODER_BYTES`.
    fn retained_bytes(&self) -> usize;
}

/// Opens a [`FrameCursor`] for a stream.
pub(crate) trait FrameSource {
    type Cursor: FrameCursor;
    fn open(&self, stream: &StreamMotion) -> Result<Self::Cursor, ImageError>;
}

#[cfg(any(feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows))))]
struct RealCursor {
    frames: CodecFrames,
    retained: usize,
}

#[cfg(any(feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows))))]
impl FrameCursor for RealCursor {
    type RawFrame = RawAnimFrame;

    fn next_raw(&mut self) -> Result<Option<Self::RawFrame>, ImageError> {
        match self.frames.next() {
            Some(Ok(frame)) => Ok(Some(frame)),
            Some(Err(e)) => Err(e),
            None => Ok(None),
        }
    }

    fn finish_raw(&self, stream: &StreamMotion, raw: Self::RawFrame) -> Result<Arc<[Mip]>, ImageError> {
        let mips = decode_frame_mips(raw, stream.transform.as_ref(), stream.max_px, stream.limits)?;
        Ok(Arc::from(mips))
    }

    fn retained_bytes(&self) -> usize {
        self.retained
    }
}

#[cfg(not(any(feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows)))))]
struct RealCursor;

#[cfg(not(any(feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows)))))]
impl FrameCursor for RealCursor {
    type RawFrame = ();

    fn next_raw(&mut self) -> Result<Option<Self::RawFrame>, ImageError> {
        Ok(None)
    }

    fn finish_raw(&self, _stream: &StreamMotion, _raw: Self::RawFrame) -> Result<Arc<[Mip]>, ImageError> {
        Err(ImageError("no animated image codecs enabled".into()))
    }

    fn retained_bytes(&self) -> usize {
        0
    }
}

struct RealFrameSource;

impl FrameSource for RealFrameSource {
    type Cursor = RealCursor;

    fn open(&self, stream: &StreamMotion) -> Result<Self::Cursor, ImageError> {
        #[cfg(any(feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows))))]
        {
            let (frames, (w, h)) = open_frames(stream.kind, Arc::clone(&stream.bytes), stream.limits, stream.max_px.is_some())?;
            let retained = (w as usize).saturating_mul(h as usize).saturating_mul(4 * CODEC_CANVASES);
            Ok(RealCursor { frames, retained })
        }
        #[cfg(not(any(feature = "gif", feature = "webp", feature = "png", all(feature = "avif", not(target_arch = "arm")), all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows)))))]
        {
            let _ = stream;
            Err(ImageError("no animated image codecs enabled".into()))
        }
    }
}

struct ActiveDecoder<C> {
    generation: u64,
    next_index: usize,
    cursor: C,
    /// `FrameCursor::retained_bytes` when opened.
    bytes: usize,
    /// `WorkerEngine::uses` when last decoded from, for least-recently-used eviction.
    last_used: u64,
}

/// Single-threaded command processor owning the `!Send` decoders.
pub(crate) struct WorkerEngine<S: FrameSource> {
    source: S,
    decoders: HashMap<u64, ActiveDecoder<S::Cursor>>,
    /// Sum of `ActiveDecoder::bytes` over `decoders`.
    bytes: usize,
    /// Decode turns that used a decoder so far.
    uses: u64,
}

impl<S: FrameSource> WorkerEngine<S> {
    pub(crate) fn new(source: S) -> Self {
        Self { source, decoders: HashMap::default(), bytes: 0, uses: 0 }
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn has_decoder(&self, id: u64) -> bool {
        self.decoders.contains_key(&id)
    }

    /// Open decoders and the decoded bytes they hold, checked against the per-decoder sum.
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn decoder_load(&self) -> (usize, usize) {
        assert_eq!(self.bytes, self.decoders.values().map(|d| d.bytes).sum::<usize>());
        (self.decoders.len(), self.bytes)
    }

    fn remove_decoder(&mut self, id: u64) {
        if let Some(dec) = self.decoders.remove(&id) {
            self.bytes -= dec.bytes;
        }
    }

    fn release_older(&mut self, id: u64, before_generation: u64) {
        if self.decoders.get(&id).is_some_and(|d| d.generation < before_generation) {
            self.remove_decoder(id);
        }
    }

    /// Opens `id`'s decoder (none may be open), first closing the least recently used ones
    /// until it fits under `MAX_DECODERS` and `MAX_DECODER_BYTES`.
    fn insert_decoder(&mut self, id: u64, generation: u64, cursor: S::Cursor) {
        debug_assert!(!self.decoders.contains_key(&id));
        let bytes = cursor.retained_bytes();
        while self.decoders.len() >= MAX_DECODERS
            || (!self.decoders.is_empty() && self.bytes.saturating_add(bytes) > MAX_DECODER_BYTES)
        {
            let Some(lru) = self.decoders.iter().min_by_key(|(_, d)| d.last_used).map(|(&id, _)| id) else { break };
            self.remove_decoder(lru);
        }
        self.uses += 1;
        self.bytes += bytes;
        self.decoders.insert(id, ActiveDecoder { generation, next_index: 0, cursor, bytes, last_used: self.uses });
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn decoder_next_index(&self, id: u64) -> Option<usize> {
        self.decoders.get(&id).map(|d| d.next_index)
    }

    /// Executes one command, calling `has_waiters` to check queue contention and `requeue`
    /// when a bounded turn or a pending newer target needs another turn.
    pub(crate) fn handle(
        &mut self,
        cmd: WorkerCmd,
        has_waiters: impl Fn() -> bool,
        mut requeue: impl FnMut(WorkerCmd),
    ) {
        match cmd {
            WorkerCmd::Release { id, before_generation } => self.release_older(id, before_generation),
            WorkerCmd::Decode { stream, generation } => {
                let BeginDecision::Decode { target } = stream.begin(generation) else {
                    return;
                };
                let outcome = self.decode_turn(&stream, generation, target, &has_waiters);
                let effects = stream.finish(generation, outcome);
                let mut should_notify = false;
                for effect in effects {
                    match effect {
                        SlotEffect::Enqueue { generation } => {
                            requeue(WorkerCmd::Decode { stream: Arc::clone(&stream), generation });
                        }
                        SlotEffect::Release { before_generation } => self.release_older(stream.id, before_generation),
                        SlotEffect::Notify => should_notify = true,
                    }
                }
                if should_notify {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        stream.notify();
                    }))
                    .ok();
                }
            }
        }
    }

    fn decode_turn(
        &mut self,
        stream: &StreamMotion,
        generation: u64,
        target: usize,
        has_waiters: &impl Fn() -> bool,
    ) -> FinishOutcome {
        let need_open = match self.decoders.get_mut(&stream.id) {
            Some(dec) if dec.next_index <= target => {
                dec.generation = generation;
                self.uses += 1;
                dec.last_used = self.uses;
                false
            }
            _ => true,
        };
        if need_open {
            self.remove_decoder(stream.id);
            let opened = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.source.open(stream)));
            let Ok(Ok(cursor)) = opened else {
                return FinishOutcome::Failed { failed_index: 1 };
            };
            self.insert_decoder(stream.id, generation, cursor);
        }

        let mut steps = 0usize;
        let mut last_raw: Option<(usize, <S::Cursor as FrameCursor>::RawFrame)> = None;
        loop {
            let Some(dec) = self.decoders.get_mut(&stream.id) else {
                return FinishOutcome::Failed { failed_index: target };
            };
            if dec.next_index > target {
                break;
            }
            if steps >= CONTENDED_TURN_FRAMES && has_waiters() {
                break;
            }
            if !stream.is_generation(generation) {
                return FinishOutcome::Failed { failed_index: usize::MAX };
            }
            let current_idx = dec.next_index;
            let step = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| dec.cursor.next_raw()));
            match step {
                Ok(Ok(Some(raw))) => {
                    dec.next_index += 1;
                    steps += 1;
                    last_raw = Some((current_idx, raw));
                }
                Ok(Ok(None)) | Ok(Err(_)) | Err(_) => {
                    self.remove_decoder(stream.id);
                    return FinishOutcome::Failed { failed_index: current_idx };
                }
            }
        }

        let Some((index, raw)) = last_raw else {
            return FinishOutcome::Failed { failed_index: target };
        };
        let reached_target = index == target;
        let Some(dec) = self.decoders.get(&stream.id) else {
            return FinishOutcome::Failed { failed_index: index };
        };
        let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| dec.cursor.finish_raw(stream, raw)));
        match built {
            Ok(Ok(mips)) => FinishOutcome::Frame { index, mips, reached_target },
            Ok(Err(_)) | Err(_) => {
                self.remove_decoder(stream.id);
                FinishOutcome::Failed { failed_index: index }
            }
        }
    }
}

pub(super) struct QueueState {
    cmds: VecDeque<WorkerCmd>,
    running: bool,
}

impl QueueState {
    /// Queued commands and whether a worker thread is running, for tests.
    #[cfg(test)]
    pub(super) fn test_state(&self) -> (usize, bool) {
        (self.cmds.len(), self.running)
    }
}

static WORKER: (Mutex<QueueState>, Condvar) = (
    Mutex::new(QueueState { cmds: VecDeque::new(), running: false }),
    Condvar::new(),
);

#[cfg(test)]
pub(super) fn test_running_queue(cmds: Vec<WorkerCmd>) -> Mutex<QueueState> {
    Mutex::new(QueueState { cmds: cmds.into(), running: true })
}

fn has_queued_decode(cmds: &VecDeque<WorkerCmd>) -> bool {
    cmds.iter().any(|c| matches!(c, WorkerCmd::Decode { .. }))
}

/// Enqueues a decode turn for `stream` at `generation`, lazily spawning `rune-anim` if idle.
pub(super) fn enqueue(stream: Arc<StreamMotion>, generation: u64) {
    enqueue_with(stream, generation, || {
        std::thread::Builder::new().name("rune-anim".into()).spawn(worker_loop)
    });
}

fn enqueue_with(
    stream: Arc<StreamMotion>,
    generation: u64,
    spawn: impl FnOnce() -> std::io::Result<std::thread::JoinHandle<()>>,
) {
    let mut q = WORKER.0.lock().unwrap_or_else(|e| e.into_inner());
    q.cmds.push_back(WorkerCmd::Decode { stream, generation });
    if q.running {
        WORKER.1.notify_one();
        return;
    }
    q.running = true;
    drop(q);
    if spawn().is_err() {
        // Stop the worker and take back its queue before dropping it: dropping the last
        // `Arc<StreamMotion>` runs `StreamMotion::drop`, which takes this same lock through
        // `release_if_running`, so dropping it here would deadlock every later image decode.
        let stale = stop_and_take(&WORKER.0);
        drop(stale);
    }
}

/// Stops the worker and takes back its queued commands. The caller drops them after releasing
/// the lock: dropping the last `Arc<StreamMotion>` runs `StreamMotion::drop`, which takes this
/// same lock through `release_if_running`, so dropping them under it deadlocks every later
/// image decode.
pub(super) fn stop_and_take(lock: &Mutex<QueueState>) -> Vec<WorkerCmd> {
    let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
    q.running = false;
    std::mem::take(&mut q.cmds).into()
}

/// Releases any decoder for `id` older than `before_generation` if the worker is currently running.
/// Spawns no thread when the worker is already stopped (no decoders exist).
pub(super) fn release_if_running(id: u64, before_generation: u64) {
    let mut q = WORKER.0.lock().unwrap_or_else(|e| e.into_inner());
    if !q.running {
        return;
    }
    q.cmds.push_back(WorkerCmd::Release { id, before_generation });
    WORKER.1.notify_one();
}

struct AnimWorkerGuard<'a> {
    queue: &'a Mutex<QueueState>,
    active: bool,
}

impl Drop for AnimWorkerGuard<'_> {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let respawn = {
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            if q.cmds.is_empty() {
                q.running = false;
                false
            } else {
                true
            }
        };
        if respawn
            && std::thread::Builder::new().name("rune-anim".into()).spawn(worker_loop).is_err()
        {
            let stale = stop_and_take(self.queue);
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(stale))).ok();
        }
    }
}

fn worker_loop() {
    let mut guard = AnimWorkerGuard { queue: &WORKER.0, active: true };
    let mut engine = WorkerEngine::new(RealFrameSource);
    loop {
        let cmd = {
            let mut q = WORKER.0.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(cmd) = q.cmds.pop_front() {
                    break cmd;
                }
                let (next_q, wait) = WORKER.1.wait_timeout(q, IDLE_EXIT).unwrap_or_else(|e| e.into_inner());
                q = next_q;
                if let Some(cmd) = q.cmds.pop_front() {
                    break cmd;
                }
                if wait.timed_out() {
                    q.running = false;
                    guard.active = false;
                    return;
                }
            }
        };
        engine.handle(
            cmd,
            || {
                let q = WORKER.0.lock().unwrap_or_else(|e| e.into_inner());
                has_queued_decode(&q.cmds)
            },
            |next_cmd| {
                let mut q = WORKER.0.lock().unwrap_or_else(|e| e.into_inner());
                q.cmds.push_back(next_cmd);
            },
        );
    }
}

#[cfg(test)]
mod unwind_tests {
    use super::*;

    #[test]
    fn anim_worker_guard_clears_running_when_empty_on_unwind() {
        let queue = test_running_queue(Vec::new());
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = AnimWorkerGuard { queue: &queue, active: true };
            panic!("simulated worker unwind");
        }));
        assert!(res.is_err());
        assert_eq!(queue.lock().unwrap().test_state(), (0, false));
    }
}
