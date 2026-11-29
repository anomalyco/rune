//! Shared, lazily-started `rune-anim` decoder thread for streamed animations.
//!
//! `image::Frames` decoders are `!Send`, so one dedicated background thread owns them,
//! processes decode/release commands in FIFO order, bounds each turn to at most
//! `CONTENDED_TURN_FRAMES` frames while other animations are waiting, isolates codec panics per
//! animation, and exits after `IDLE_EXIT` with no queued work.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use super::stream::{BeginDecision, FinishOutcome, SlotEffect, StreamMotion};
use super::{CodecFrames, decode_frame_mips, open_frames};
use crate::{ImageError, Mip};

/// Maximum frames decoded in one turn while another animation is waiting in the queue.
pub(crate) const CONTENDED_TURN_FRAMES: usize = 4;
/// Idle timeout before the shared `rune-anim` thread exits and drops all open decoders.
const IDLE_EXIT: Duration = Duration::from_secs(3);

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
    fn finish_raw(&self, stream: &StreamMotion, raw: Self::RawFrame) -> Result<Arc<Vec<Mip>>, ImageError>;
}

/// Opens a [`FrameCursor`] for a stream.
pub(crate) trait FrameSource {
    type Cursor: FrameCursor;
    fn open(&self, stream: &StreamMotion) -> Result<Self::Cursor, ImageError>;
}

struct RealCursor(CodecFrames);

impl FrameCursor for RealCursor {
    type RawFrame = image::Frame;

    fn next_raw(&mut self) -> Result<Option<Self::RawFrame>, ImageError> {
        match self.0.next() {
            Some(Ok(frame)) => Ok(Some(frame)),
            Some(Err(e)) => Err(ImageError(e.to_string())),
            None => Ok(None),
        }
    }

    fn finish_raw(&self, stream: &StreamMotion, raw: Self::RawFrame) -> Result<Arc<Vec<Mip>>, ImageError> {
        let mips = decode_frame_mips(raw.into_buffer(), stream.transform.as_ref(), stream.max_px)?;
        Ok(Arc::new(mips))
    }
}

struct RealFrameSource;

impl FrameSource for RealFrameSource {
    type Cursor = RealCursor;

    fn open(&self, stream: &StreamMotion) -> Result<Self::Cursor, ImageError> {
        Ok(RealCursor(open_frames(stream.kind, Arc::clone(&stream.bytes), stream.limits)?))
    }
}

struct ActiveDecoder<C> {
    generation: u64,
    next_index: usize,
    cursor: C,
}

/// Single-threaded command processor owning the `!Send` decoders.
pub(crate) struct WorkerEngine<S: FrameSource> {
    source: S,
    decoders: HashMap<u64, ActiveDecoder<S::Cursor>>,
}

impl<S: FrameSource> WorkerEngine<S> {
    pub(crate) fn new(source: S) -> Self {
        Self { source, decoders: HashMap::new() }
    }

    #[cfg(test)]
    pub(crate) fn has_decoder(&self, id: u64) -> bool {
        self.decoders.contains_key(&id)
    }

    #[cfg(test)]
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
            WorkerCmd::Release { id, before_generation } => {
                if self.decoders.get(&id).is_some_and(|d| d.generation < before_generation) {
                    self.decoders.remove(&id);
                }
            }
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
                        SlotEffect::Release { before_generation } => {
                            if self.decoders.get(&stream.id).is_some_and(|d| d.generation < before_generation) {
                                self.decoders.remove(&stream.id);
                            }
                        }
                        SlotEffect::Notify => should_notify = true,
                    }
                }
                if should_notify {
                    stream.notify();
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
                false
            }
            _ => true,
        };
        if need_open {
            self.decoders.remove(&stream.id);
            let opened = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.source.open(stream)));
            let Ok(Ok(cursor)) = opened else {
                return FinishOutcome::Failed { failed_index: 1 };
            };
            self.decoders.insert(stream.id, ActiveDecoder { generation, next_index: 0, cursor });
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
                    self.decoders.remove(&stream.id);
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
                self.decoders.remove(&stream.id);
                FinishOutcome::Failed { failed_index: index }
            }
        }
    }
}

struct QueueState {
    cmds: VecDeque<WorkerCmd>,
    running: bool,
}

static WORKER: (Mutex<QueueState>, Condvar) = (
    Mutex::new(QueueState { cmds: VecDeque::new(), running: false }),
    Condvar::new(),
);

fn has_queued_decode(cmds: &VecDeque<WorkerCmd>) -> bool {
    cmds.iter().any(|c| matches!(c, WorkerCmd::Decode { .. }))
}

/// Enqueues a decode turn for `stream` at `generation`, lazily spawning `rune-anim` if idle.
pub(super) fn enqueue(stream: Arc<StreamMotion>, generation: u64) {
    let mut q = WORKER.0.lock().unwrap_or_else(|e| e.into_inner());
    q.cmds.push_back(WorkerCmd::Decode { stream, generation });
    if q.running {
        WORKER.1.notify_one();
        return;
    }
    q.running = true;
    drop(q);
    if std::thread::Builder::new().name("rune-anim".into()).spawn(worker_loop).is_err() {
        let mut q = WORKER.0.lock().unwrap_or_else(|e| e.into_inner());
        q.running = false;
        q.cmds.clear();
    }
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

fn worker_loop() {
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
