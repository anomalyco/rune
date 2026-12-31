//! Batch execution state, timestamp planning, and bounded worker queue for video thumbnails.

#[cfg(any(not(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_os = "windows", feature = "windows-media"), target_os = "linux")), test))]
use super::{Handle, Thumbnails};
#[cfg(all(test, not(target_arch = "wasm32")))]
use super::TestOpener;
use super::{Thumbnail, ThumbnailPrecision, ThumbnailRequest};
#[cfg(not(target_arch = "wasm32"))]
use crate::lock::lock;
use crate::video::{MediaSource, WakerSlot};
use rune_image::Pixels;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Condvar, Mutex};
use std::sync::{Arc, OnceLock};

const PHASE_QUEUED: u8 = 0;
pub(super) const PHASE_DONE: u8 = 2;
const CANCELLED: &str = "cancelled";
#[cfg(any(not(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_os = "windows", feature = "windows-media"), target_os = "linux")), test))]
const UNSUPPORTED: &str = "video thumbnails aren't supported on this platform yet";

#[cfg_attr(not(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_os = "windows", feature = "windows-media"), target_os = "linux", all(test, not(target_arch = "wasm32")))), allow(dead_code))]
struct DecodeStep {
    at: f64,
    slots: Vec<usize>,
}

#[cfg_attr(not(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_os = "windows", feature = "windows-media"), target_os = "linux", all(test, not(target_arch = "wasm32")))), allow(dead_code))]
pub(super) struct BatchState {
    source: MediaSource,
    headers: Vec<(String, String)>,
    max_size: u32,
    precision: ThumbnailPrecision,
    frames: Vec<Thumbnail>,
    plan: Vec<DecodeStep>,
    cancelled: AtomicBool,
    pub(super) phase: AtomicU8,
    pub(super) completed: AtomicUsize,
    pub(super) generation: AtomicU64,
    pub(super) waker: WakerSlot,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) done_lock: Mutex<bool>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) done_cv: Condvar,
    #[cfg(all(test, not(target_arch = "wasm32")))]
    test_opener: Option<TestOpener>,
}

impl BatchState {
    fn new(
        req: ThumbnailRequest,
        frames: Vec<Thumbnail>,
        plan: Vec<DecodeStep>,
        phase: u8,
        #[cfg(all(test, not(target_arch = "wasm32")))] test_opener: Option<TestOpener>,
    ) -> Arc<Self> {
        let state = Arc::new(Self {
            source: req.source,
            headers: req.headers,
            max_size: req.max_size,
            precision: req.precision,
            frames,
            plan,
            cancelled: AtomicBool::new(false),
            phase: AtomicU8::new(phase),
            completed: AtomicUsize::new(0),
            generation: AtomicU64::new(0),
            waker: WakerSlot::default(),
            #[cfg(not(target_arch = "wasm32"))]
            done_lock: Mutex::new(false),
            #[cfg(not(target_arch = "wasm32"))]
            done_cv: Condvar::new(),
            #[cfg(all(test, not(target_arch = "wasm32")))]
            test_opener,
        });
        if let Some(waker) = req.waker {
            state.waker.set(waker);
        }
        state
    }

    #[cfg(any(not(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_os = "windows", feature = "windows-media"), target_os = "linux")), test))]
    pub(super) fn start_unsupported(req: ThumbnailRequest) -> Thumbnails {
        let frames = make_frames(&req.times);
        let state = Self::new(
            req,
            frames.clone(),
            Vec::new(),
            PHASE_DONE,
            #[cfg(all(test, not(target_arch = "wasm32")))]
            None,
        );
        if !frames.is_empty() {
            state.fail_remaining(UNSUPPORTED);
        } else {
            state.finish_done();
        }
        Thumbnails(Arc::new(Handle { frames, state }))
    }

    pub(super) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        if self.phase.compare_exchange(PHASE_QUEUED, PHASE_DONE, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            self.fail_remaining(CANCELLED);
        }
    }

    fn tell_caught(&self, generation: u64) {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.waker.tell(generation);
        }))
        .ok();
    }

    fn settle_error(&self, idx: usize, message: String) -> bool {
        if self.frames[idx].outcome.set(Err(message)).is_ok() {
            self.completed.fetch_add(1, Ordering::AcqRel);
            self.generation.fetch_add(1, Ordering::AcqRel);
            true
        } else {
            false
        }
    }

    fn fail_remaining(&self, message: &str) {
        for idx in 0..self.frames.len() {
            if self.frames[idx].outcome.get().is_none() {
                let _ = self.settle_error(idx, message.to_string());
            }
        }
        self.finish_done();
    }

    fn finish_done(&self) {
        self.phase.store(PHASE_DONE, Ordering::Release);
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        self.tell_caught(generation);
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut done = lock(&self.done_lock);
            *done = true;
            self.done_cv.notify_all();
        }
    }
}

fn make_frames(times: &[f64]) -> Vec<Thumbnail> {
    times
        .iter()
        .map(|&requested_time| Thumbnail {
            requested_time,
            pixels: Pixels::new(),
            outcome: Arc::new(OnceLock::new()),
        })
        .collect()
}

#[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_os = "windows", feature = "windows-media"), target_os = "linux", all(test, not(target_arch = "wasm32"))))]
mod worker {
    #[cfg(test)]
    use super::super::TestOpener;
    use super::super::{DecodedFrame, Handle, ThumbnailPrecision, ThumbnailRequest, Thumbnails};
    #[cfg(not(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_os = "windows", feature = "windows-media"), target_os = "linux")))]
    use super::UNSUPPORTED;
    use super::{BatchState, CANCELLED, DecodeStep, PHASE_DONE, PHASE_QUEUED, make_frames};
    use crate::lock::lock;
    use std::collections::{BTreeMap, VecDeque};
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};

    pub(in crate::video::thumbnails) const MAX_WORKERS: usize = 4;
    const PHASE_RUNNING: u8 = 1;
    const INVALID_TIMESTAMP: &str = "invalid timestamp";

    impl BatchState {
        pub(in crate::video::thumbnails) fn start_queued(
            req: ThumbnailRequest,
            #[cfg(test)] test_opener: Option<TestOpener>,
        ) -> Thumbnails {
            let frames = make_frames(&req.times);
            let (plan, invalid) = build_plan(&req.times);
            let state = Self::new(
                req,
                frames.clone(),
                plan,
                PHASE_QUEUED,
                #[cfg(test)]
                test_opener,
            );
            for idx in invalid {
                let _ = state.settle_error(idx, INVALID_TIMESTAMP.to_string());
            }
            if state.plan.is_empty() {
                state.finish_done();
            } else {
                let generation = state.generation.load(Ordering::Acquire);
                state.tell_caught(generation);
                if !enqueue(state.clone()) {
                    state.fail_remaining("couldn't start a thumbnail decoder worker");
                }
            }
            Thumbnails(Arc::new(Handle { frames, state }))
        }

        fn is_cancelled(&self) -> bool {
            self.cancelled.load(Ordering::Acquire)
        }

        fn settle_ok(&self, slots: &[usize], frame: DecodedFrame) {
            let DecodedFrame { width, height, rgba, gamut, actual_time } = frame;
            let last = slots.len().saturating_sub(1);
            let mut rgba = Some(rgba);
            let mut any = false;
            for (pos, &idx) in slots.iter().enumerate() {
                let slot = &self.frames[idx];
                if slot.outcome.get().is_some() {
                    continue;
                }
                let buf = if pos == last {
                    rgba.take().unwrap_or_default()
                } else {
                    rgba.as_ref().cloned().unwrap_or_default()
                };
                // Store pixels before publishing the outcome so any observer seeing `is_ready()`
                // already observes the populated pixel buffer, dimensions, and gamut.
                slot.pixels.set_gamut(width, height, buf, gamut);
                if slot.outcome.set(Ok(actual_time)).is_ok() {
                    self.completed.fetch_add(1, Ordering::AcqRel);
                    any = true;
                }
            }
            if any {
                let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
                self.tell_caught(generation);
            }
        }

        fn open_and_drive<D>(
            &self,
            opened: Result<D, String>,
            decode: impl FnMut(&mut D, f64, u32, ThumbnailPrecision) -> Result<DecodedFrame, String>,
        ) {
            match opened {
                Ok(decoder) => self.drive_decoder(decoder, decode),
                Err(err) => self.fail_remaining(&err),
            }
        }

        fn drive_decoder<D>(
            &self,
            mut decoder: D,
            mut decode: impl FnMut(&mut D, f64, u32, ThumbnailPrecision) -> Result<DecodedFrame, String>,
        ) {
            for step in &self.plan {
                if self.is_cancelled() {
                    drop(decoder);
                    self.fail_remaining(CANCELLED);
                    return;
                }
                let decoded = decode(&mut decoder, step.at, self.max_size, self.precision);
                if self.is_cancelled() {
                    drop(decoder);
                    self.fail_remaining(CANCELLED);
                    return;
                }
                match decoded {
                    Ok(frame) => self.settle_ok(&step.slots, frame),
                    Err(err) => {
                        let mut any = false;
                        for &idx in &step.slots {
                            any |= self.settle_error(idx, err.clone());
                        }
                        if any {
                            let generation = self.generation.load(Ordering::Acquire);
                            self.tell_caught(generation);
                        }
                    }
                }
            }
            drop(decoder);
            self.finish_done();
        }

        fn run(&self) {
            if self.phase.compare_exchange(PHASE_QUEUED, PHASE_RUNNING, Ordering::AcqRel, Ordering::Acquire).is_err() {
                return;
            }
            struct RunGuard<'a>(&'a BatchState);
            impl Drop for RunGuard<'_> {
                fn drop(&mut self) {
                    if self.0.phase.load(Ordering::Acquire) != PHASE_DONE {
                        let msg = if self.0.is_cancelled() { CANCELLED } else { "thumbnail decoder panicked" };
                        self.0.fail_remaining(msg);
                    }
                }
            }
            let _guard = RunGuard(self);
            if self.is_cancelled() {
                self.fail_remaining(CANCELLED);
                return;
            }
            #[cfg(test)]
            if let Some(opener) = &self.test_opener {
                self.open_and_drive(
                    opener(&self.source, &self.headers, self.max_size, self.precision),
                    |d, at, max, prec| d.decode(at, max, prec),
                );
                return;
            }
            if self.source.is_live() {
                self.fail_remaining("thumbnails are not supported for live media streams");
                return;
            }
            #[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media")))]
            self.open_and_drive(
                crate::video::macos::open_thumbnails(&self.source, &self.headers, self.max_size, self.precision),
                |d, at, max, prec| d.decode(at, max, prec),
            );
            #[cfg(all(target_os = "windows", feature = "windows-media"))]
            self.open_and_drive(
                crate::video::windows::still::open_thumbnails(&self.source, &self.headers),
                |d, at, max, prec| d.decode(at, max, prec),
            );
            #[cfg(target_os = "linux")]
            self.open_and_drive(
                crate::video::linux::still::open_thumbnails(&self.source, &self.headers),
                |d, at, max, prec| d.decode(at, max, prec),
            );
            #[cfg(not(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_os = "windows", feature = "windows-media"), target_os = "linux")))]
            self.fail_remaining(UNSUPPORTED);
        }
    }

    /// Groups finite timestamps (negative clamped to `0.0`) in ascending order, deduplicating equal
    /// clamped timestamps while recording every original slot index, and collects non-finite indices.
    fn build_plan(times: &[f64]) -> (Vec<DecodeStep>, Vec<usize>) {
        let mut invalid = Vec::new();
        // All finite values >= 0.0 share the same total order under `to_bits()` once `-0.0` is
        // normalized to `+0.0`.
        let mut by_time: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
        for (idx, &t) in times.iter().enumerate() {
            if !t.is_finite() {
                invalid.push(idx);
                continue;
            }
            let clamped = if t <= 0.0 { 0.0 } else { t };
            by_time.entry(clamped.to_bits()).or_default().push(idx);
        }
        let plan = by_time
            .into_iter()
            .map(|(bits, slots)| DecodeStep { at: f64::from_bits(bits), slots })
            .collect();
        (plan, invalid)
    }

    struct Queue {
        jobs: VecDeque<Arc<BatchState>>,
        workers: usize,
    }

    impl Queue {
        const fn new() -> Self {
            Self { jobs: VecDeque::new(), workers: 0 }
        }

        fn push(&mut self, state: Arc<BatchState>, pruned: &mut Vec<Arc<BatchState>>) {
            self.jobs.retain(|j| {
                if j.is_cancelled() {
                    pruned.push(j.clone());
                    false
                } else {
                    true
                }
            });
            self.jobs.push_back(state);
        }

        fn pop_front(&mut self) -> Option<Arc<BatchState>> {
            let job = self.jobs.pop_front();
            if job.is_none() && self.jobs.capacity() > 64 {
                self.jobs.shrink_to(16);
            }
            job
        }
    }

    static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());

    #[cfg(test)]
    pub(in crate::video) fn shrink_oversized_empty_queue_sample(burst: usize) -> (usize, usize) {
        let mut q = Queue::new();
        let mut pruned = Vec::new();
        for i in 0..burst {
            let state = BatchState::new(
                ThumbnailRequest::new(format!("burst-{i}.mp4")),
                Vec::new(),
                Vec::new(),
                PHASE_DONE,
                None,
            );
            q.push(state, &mut pruned);
        }
        let peak_cap = q.jobs.capacity();
        while q.pop_front().is_some() {}
        (peak_cap, q.jobs.capacity())
    }

    fn enqueue(state: Arc<BatchState>) -> bool {
        let mut pruned = Vec::new();
        let mut q = lock(&QUEUE);
        q.push(state, &mut pruned);
        let most = MAX_WORKERS.min(std::thread::available_parallelism().map_or(1, |n| n.get()));
        if q.workers >= most {
            drop(q);
            drop(pruned);
            return true;
        }
        q.workers += 1;
        drop(q);
        drop(pruned);
        if rune_core::task::spawn("rune-thumbnails", worker_loop).is_ok() {
            return true;
        }
        let mut q = lock(&QUEUE);
        q.workers -= 1;
        if q.workers > 0 {
            return true;
        }
        let popped = q.jobs.pop_back();
        drop(q);
        drop(popped);
        false
    }

    fn worker_loop() {
        struct WorkerGuard {
            active: bool,
        }
        impl Drop for WorkerGuard {
            fn drop(&mut self) {
                if !self.active {
                    return;
                }
                let respawn = {
                    let mut q = lock(&QUEUE);
                    if q.jobs.is_empty() {
                        if q.jobs.capacity() > 64 {
                            q.jobs.shrink_to(16);
                        }
                        q.workers -= 1;
                        false
                    } else {
                        true
                    }
                };
                if respawn && rune_core::task::spawn("rune-thumbnails", worker_loop).is_err() {
                    let mut q = lock(&QUEUE);
                    q.workers -= 1;
                    if q.workers == 0 {
                        let drained: Vec<_> = q.jobs.drain(..).collect();
                        drop(q);
                        for job in drained {
                            job.fail_remaining("couldn't start a thumbnail decoder worker");
                        }
                    }
                }
            }
        }
        let mut guard = WorkerGuard { active: true };
        loop {
            let job = {
                let mut q = lock(&QUEUE);
                let Some(job) = q.pop_front() else {
                    q.workers -= 1;
                    guard.active = false;
                    return;
                };
                job
            };
            job.run();
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(super) use worker::MAX_WORKERS;
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(in crate::video) use worker::shrink_oversized_empty_queue_sample;
