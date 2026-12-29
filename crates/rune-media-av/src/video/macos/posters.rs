//! Bounded background poster and audio-metadata worker pool for macOS AVFoundation clips.

use super::{Decoded, asset, drive, stream};
use crate::lock::lock;
use crate::native_surface::ByteFrame;
use crate::video::phases::Effect;
use crate::video::{Kind, MediaSource, Meta, Shared};
use rune_objc::Retained;
use rune_objc::av_foundation::AVAssetImageGenerator;
use rune_core::machine::{Attempt, Effects};
use rune_core::main_queue::on_main;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, Weak};

/// Posters never need more than this many pixels per side; headless frames keep full size.
const POSTER_MAX: f64 = 1920.0;
/// Maximum concurrent background OS threads for poster and audio metadata decodes.
const MAX_POSTER_WORKERS: usize = 2;

/// A poster decode's answer: a video poster with its actual PTS and the clip's facts, a bare
/// audio clip's facts, or why it failed.
pub(super) type PosterDone = Result<(Option<(ByteFrame, f64)>, Meta), String>;

#[derive(Default)]
pub(super) struct Posters {
    pub(super) want: Option<(f64, Attempt)>,
    pub(super) busy: bool,
    /// The asking attempt, and what that decode found.
    pub(super) done: Option<(Attempt, PosterDone)>,
}

/// Starts the worker for a load `step` asked for. Call with no clip locks held.
pub(super) fn ask_posters(
    shared: &Arc<Shared>,
    posters: &Arc<Mutex<Posters>>,
    decoded: &Decoded,
    effects: Effects<Effect>,
) {
    for effect in effects {
        if let Effect::AskPoster(at, attempt) = effect {
            request_poster(shared, posters, decoded, at, attempt);
        }
    }
}

pub(super) struct PosterJob {
    pub(super) posters: Arc<Mutex<Posters>>,
    pub(super) clip: Weak<Shared>,
    pub(super) source: MediaSource,
    pub(super) headers: Vec<(String, String)>,
    pub(super) kind: Kind,
    pub(super) decoded: Decoded,
}

pub(super) struct PosterPoolState<J> {
    pub(super) jobs: VecDeque<J>,
    pub(super) workers: usize,
}

/// Bounded on-demand FIFO worker pool: spawns at most `max_workers` OS threads, exits workers
/// once the queue drains, prunes dead queued jobs on push, and settles stranded jobs without
/// panicking if thread creation fails.
pub(super) struct PosterPool<J> {
    pub(super) state: Mutex<PosterPoolState<J>>,
    max_workers: usize,
}

struct WorkerGuard<'a, J: Send + 'static> {
    pool: &'a PosterPool<J>,
    fail: fn(J),
    active: bool,
}

impl<J: Send + 'static> Drop for WorkerGuard<'_, J> {
    fn drop(&mut self) {
        if self.active {
            self.pool.retire_worker(self.fail);
        }
    }
}

impl<J: Send + 'static> PosterPool<J> {
    pub(super) const fn new(max_workers: usize) -> Self {
        Self {
            state: Mutex::new(PosterPoolState {
                jobs: VecDeque::new(),
                workers: 0,
            }),
            max_workers,
        }
    }

    fn retire_worker(&self, fail: fn(J)) {
        let stranded: Vec<J> = {
            let mut q = lock(&self.state);
            q.workers = q.workers.saturating_sub(1);
            if q.workers == 0 {
                q.jobs.drain(..).collect()
            } else {
                Vec::new()
            }
        };
        for job in stranded {
            fail(job);
        }
    }

    pub(super) fn enqueue(
        &'static self,
        job: J,
        is_live: fn(&J) -> bool,
        spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
        run: fn(J),
        fail: fn(J),
    ) {
        let mut dropped = Vec::new();
        let need_worker = {
            let mut q = lock(&self.state);
            let mut i = 0;
            while i < q.jobs.len() {
                if !is_live(&q.jobs[i]) {
                    if let Some(dead) = q.jobs.remove(i) {
                        dropped.push(dead);
                    }
                } else {
                    i += 1;
                }
            }
            q.jobs.push_back(job);
            let limit = self
                .max_workers
                .min(std::thread::available_parallelism().map_or(1, |n| n.get()))
                .max(1);
            if q.workers < limit {
                q.workers += 1;
                true
            } else {
                false
            }
        };
        drop(dropped);
        if !need_worker {
            return;
        }
        if spawn(Box::new(move || self.worker_loop(run, fail))).is_err() {
            self.retire_worker(fail);
        }
    }

    fn worker_loop(&self, run: fn(J), fail: fn(J)) {
        let mut guard = WorkerGuard {
            pool: self,
            fail,
            active: true,
        };
        while let Some(job) = self.next_job(&mut guard) {
            run(job);
        }
    }

    /// The next queued job. The last worker to leave marks its guard inactive, so its `Drop`
    /// strands whatever it finds rather than leaving it queued for a worker that never comes.
    fn next_job(&self, guard: &mut WorkerGuard<'_, J>) -> Option<J> {
        let mut q = lock(&self.state);
        let job = q.jobs.pop_front();
        if job.is_none() {
            q.workers = q.workers.saturating_sub(1);
            guard.active = false;
        }
        job
    }
}

static POSTER_POOL: PosterPool<PosterJob> = PosterPool::new(MAX_POSTER_WORKERS);

fn notify_clip(clip: Arc<Shared>, kind: Kind) {
    match kind {
        Kind::Video => clip.wake_windows(),
        Kind::Audio => on_main(move || drive(&clip)),
    }
}

pub(super) fn run_poster_job(job: PosterJob) {
    let PosterJob {
        posters,
        clip,
        source,
        headers,
        kind,
        decoded,
    } = job;
    // Keep the stream's resource-loader delegate alive until after `generator` drops (struct
    // fields drop in declaration order), because `AVAssetResourceLoader` holds its delegate weakly.
    struct OpenedPoster {
        generator: Option<Retained<AVAssetImageGenerator>>,
        ranges: Vec<(f64, f64)>,
        meta: Meta,
        _stream: Option<stream::StreamHandle>,
    }
    let mut opened: Option<OpenedPoster> = None;
    while let Some((at, attempt)) = {
        let mut slot = lock(&posters);
        let want = slot.want.take();
        if want.is_none() {
            slot.busy = false;
        }
        want
    } {
        if clip.strong_count() == 0 {
            lock(&posters).busy = false;
            break;
        }
        // AVFoundation autoreleases; this thread has no pool of its own.
        let result = rune_objc::autoreleasepool(|| {
            if opened.is_none() {
                let (mut asset, meta) = asset::open(&source, &headers, kind, &decoded)?;
                if let Some(shared) = clip.upgrade() {
                    let need_chapters = !lock(&shared.ctl).chapters_loaded;
                    if need_chapters {
                        let chapters = super::probe::read_chapters(&source, &asset);
                        crate::video::chapters::publish(&shared, chapters);
                    }
                    if kind == Kind::Video && !lock(&shared.ctl).video_streams_loaded {
                        let mut streams = super::probe::read_video_streams(&asset);
                        let parsed = crate::video::stream_info::read_source_streams(&source);
                        crate::video::stream_info::merge_video_streams(&mut streams, &parsed.video);
                        crate::video::stream_info::publish(&shared, streams, true);
                    }
                }
                let (generator, ranges) = if kind == Kind::Video && !asset::is_hls_source(&source) {
                    let ranges = asset::picture_ranges(&asset);
                    (Some(asset::generator(&asset, Some(POSTER_MAX))), ranges)
                } else {
                    (None, Vec::new())
                };
                let stream = if generator.is_some() {
                    asset.take_handle()
                } else {
                    None
                };
                opened = Some(OpenedPoster { generator, ranges, meta, _stream: stream });
            }
            let opened = opened.as_ref().unwrap();
            let meta = opened.meta;
            let frame = match &opened.generator {
                Some(g) => Some(asset::poster_image(
                    g,
                    &opened.ranges,
                    meta.frame_step(),
                    meta.frame_time(meta.frame_index(at)),
                )?),
                None => None,
            };
            Ok((frame, meta))
        });
        let prev = lock(&posters).done.replace((attempt, result));
        drop(prev);
        let Some(clip) = clip.upgrade() else {
            lock(&posters).busy = false;
            break;
        };
        notify_clip(clip, kind);
    }
    if opened.is_some() {
        rune_objc::autoreleasepool(|| drop(opened));
    }
}

pub(super) fn fail_poster_job(job: PosterJob) {
    let PosterJob {
        posters,
        clip,
        kind,
        ..
    } = job;
    let failed = {
        let mut slot = lock(&posters);
        slot.busy = false;
        if let Some((_, attempt)) = slot.want.take() {
            slot.done = Some((attempt, Err("failed to spawn media poster worker".into())));
            true
        } else {
            false
        }
    };
    if !failed {
        return;
    }
    if let Some(clip) = clip.upgrade() {
        notify_clip(clip, kind);
    }
}

/// Enqueues a clip on the bounded poster worker pool so it opens and decodes the newest
/// requested poster (none for audio), then wakes its windows, or for audio drives it on the
/// main queue. Called with no clip locks held (while no player runs, or once for a gap-fill still
/// when a ready player sits in a pictureless span with an empty surface).
pub(super) fn request_poster(
    shared: &Arc<Shared>,
    posters: &Arc<Mutex<Posters>>,
    decoded: &Decoded,
    at: f64,
    attempt: Attempt,
) {
    {
        let mut slot = lock(posters);
        slot.want = Some((at, attempt));
        if slot.busy {
            return;
        }
        slot.busy = true;
    }
    let job = PosterJob {
        posters: posters.clone(),
        clip: Arc::downgrade(shared),
        source: shared.source.clone(),
        headers: shared.headers.clone(),
        kind: shared.kind,
        decoded: decoded.clone(),
    };
    POSTER_POOL.enqueue(
        job,
        |job| job.clip.strong_count() > 0,
        |work| {
            std::thread::Builder::new()
                .name("rune-media-poster".into())
                .spawn(work)
                .map(|_| ())
        },
        run_poster_job,
        fail_poster_job,
    );
}
