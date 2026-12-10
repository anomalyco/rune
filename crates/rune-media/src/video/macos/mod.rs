//! AVFoundation: AVPlayer + AVPlayerItemVideoOutput for windows, AVAssetImageGenerator for
//! posters and headless frames, and a bare AVPlayer for audio.

mod asset;
mod park;
mod pip;
mod pip_state;
mod playback;
mod port;
mod probe;
mod stream;

#[cfg(test)]
pub(super) use asset::extension;
#[cfg(test)]
pub(crate) use asset::test_frames;
pub(super) use asset::{decode, open_thumbnails, probe};
pub(super) use pip::{can_enter_picture_in_picture, exit_picture_in_picture, is_picture_in_picture, request_picture_in_picture};
pub(super) use self::probe::probe_info;
#[cfg(test)]
pub(super) use park::{
    evictable_with, held_capacity, on_kept, parked_free, parked_with, take_other_parked_videos,
    take_other_parked_videos_keeping_self,
};

use super::phases::{Effect, Event, step};
use super::turn::{self, Turn};
use super::{Control, Kind, MediaSource, Meta, Shared, playback_enabled};
use crate::lock::lock;
use crate::native_surface::{ByteFrame, NativeSurface, Orient};
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_av_foundation::{AVAssetImageGenerator, AVPlayer, AVPlayerItem, AVPlayerItemVideoOutput};
use objc2_core_media::CMTime;
use port::Av;
use rune_core::machine::{Attempt, Effects};
use rune_core::main_queue::on_main;
use rune_core::time::Instant;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

/// Posters never need more than this many pixels per side; headless frames keep full size.
const POSTER_MAX: f64 = 1920.0;
/// Maximum concurrent background OS threads for poster and audio metadata decodes.
const MAX_POSTER_WORKERS: usize = 2;
/// How often playing audio checks for its end, loops and loading.
const AUDIO_TICK: Duration = Duration::from_millis(50);

#[derive(Default)]
pub(crate) struct Native {
    /// Headless decodes reuse one generator.
    pub(super) generator: Option<Retained<AVAssetImageGenerator>>,
    /// Keeps an in-memory stream's loader delegate alive while its generator decodes.
    pub(super) _stream: Option<stream::StreamHandle>,
    pub(super) player: Option<Player>,
    pub(super) posters: Arc<Mutex<Posters>>,
    pub(super) decoded: Decoded,
    /// Consecutive in-place `AVPlayer` recreations carried across the teardown frame so a corrupt
    /// local video hits `MAX_STALL_RECREATES` instead of looping forever.
    pub(super) pending_recreates: u8,
    pub(super) pip: Arc<pip::PipSlot>,
}

/// Audio AVFoundation can't read, decoded once on the load worker (or a headless probe) to a WAV
/// it can, which every player for the clip then opens.
#[cfg(feature = "ogg-audio")]
pub(super) type Decoded = Arc<std::sync::OnceLock<Result<Option<super::foreign::Wav>, String>>>;
#[cfg(not(feature = "ogg-audio"))]
#[derive(Clone, Default)]
pub(super) struct Decoded;
// SAFETY: the generator is only used under the Shared mutex. Player objects are created, used and
// released on the main thread: pulls and audio ticks run there and `Player`'s drop hops to it.
#[allow(unsafe_code)]
unsafe impl Send for Native {}

/// A poster decode's answer: a video poster with its actual PTS and the clip's facts, a bare
/// audio clip's facts, or why it failed.
pub(super) type PosterDone = Result<(Option<(ByteFrame, f64)>, Meta), String>;

#[derive(Default)]
pub(super) struct Posters {
    want: Option<(f64, Attempt)>,
    busy: bool,
    /// The asking attempt, and what that decode found.
    pub(super) done: Option<(Attempt, PosterDone)>,
}

pub(super) struct Player {
    // Some until dropped; `Drop` moves the objects to the main thread.
    pub(super) objects: Option<Objects>,
    /// Video: how its buffers turn upright (they ignore the track's `preferredTransform`).
    pub(super) orient: Orient,
    /// Exact `CMTime` of the last picture delivered by `AVPlayerItemVideoOutput`, preserved
    /// without an `f64` round-trip so snapping to the frame start cannot round into a neighbour.
    pub(super) shown_cm: Option<CMTime>,
    /// Set during a snap-before-step so any duplicate pixel buffer AVFoundation re-emits for the
    /// already-shown frame is discarded rather than flashing or ending `Settle::Seeking` early.
    pub(super) suppress_cm: Option<CMTime>,
    /// Whether this player reads from a local file (no network buffering heuristic).
    pub(super) is_local: bool,
    /// Monotonic counter fencing `seekToTime:completionHandler:` callbacks.
    pub(super) seek_seq: u64,
    /// Active asynchronous seek whose completion handler defers playback start and suppresses
    /// stale pre-seek pixel buffers.
    pub(super) pending_seek: Option<playback::PendingSeek>,
    /// True when the latest seek/restart was started while playing, so pausing off-screen
    /// remains immediately evictable instead of stranding a live `AVPlayer`.
    pub(super) last_seek_from_play: bool,
    /// Last positive playback rate sent to `AVPlayer` (0 when paused), used to retry playback
    /// without seeking back to 0 if `AVPlayer` unexpectedly drops to `Paused` before clip end.
    pub(super) desired_rate: f32,
    /// Timestamp of the last positive rate command, throttling unexpected-pause retries.
    pub(super) last_resume: Option<Instant>,
    /// Post-seek/resume lower bound holding `time()` during CoreMedia's future-anchored preroll.
    pub(super) playback_floor: Option<playback::PlaybackFloor>,
    /// Latest frame PTS delivered since the last seek/restart/step, used to guard recreation.
    pub(super) shown_since_seek: Option<f64>,
    /// Signed numeric `itemTimeForHostTime:` read in the latest `frame()` pull.
    pub(super) last_raw_item_time: Option<f64>,
    /// Tracks silent local-video stalls where `currentTime()` stays frozen past startup.
    pub(super) stalls: playback::StallTracker,
}
pub(super) struct Objects {
    pub(super) player: Retained<AVPlayer>,
    pub(super) item: Retained<AVPlayerItem>,
    /// None for audio.
    pub(super) output: Option<Retained<AVPlayerItemVideoOutput>>,
    /// `NSNotificationCenter` token for `AVPlayerItemDidPlayToEndTimeNotification`, removed on drop.
    pub(super) end_observer: Option<Retained<objc2::runtime::AnyObject>>,
    /// Set when `item` posts `AVPlayerItemDidPlayToEndTimeNotification`; cleared on seek/start.
    pub(super) ended: Arc<AtomicBool>,
    /// Keeps an in-memory stream's loader delegate alive while the item can still load.
    pub(super) _stream: Option<stream::StreamHandle>,
    pip: Option<pip::PipController>,
}

impl Player {
    pub(super) fn new(objects: Objects, is_local: bool) -> Self {
        Self {
            objects: Some(objects),
            orient: Orient::UP,
            shown_cm: None,
            suppress_cm: None,
            is_local,
            seek_seq: 0,
            pending_seek: None,
            last_seek_from_play: false,
            desired_rate: 0.0,
            last_resume: None,
            playback_floor: None,
            shown_since_seek: None,
            last_raw_item_time: None,
            stalls: playback::StallTracker::default(),
        }
    }
}

impl Drop for Player {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        let Some(objects) = self.objects.take() else { return };
        if MainThreadMarker::new().is_some() {
            port::release_objects(objects);
            return;
        }
        // The last handle went away on another thread: release on the main queue.
        struct Release(Objects);
        // SAFETY: `Release` only transfers `Objects` into `on_main` so `AVPlayer` is paused,
        // detached from its item/output/observer, and dropped on the main thread.
        unsafe impl Send for Release {}
        let release = Release(objects);
        on_main(move || {
            let release = release; // Whole, so the closure is Send.
            port::release_objects(release.0);
        });
    }
}

/// Every live audio player, for the tick.
static AUDIO: Mutex<Vec<Weak<Shared>>> = Mutex::new(Vec::new());
/// Some audio clip wants ticking. Written on the main thread.
static AUDIO_BUSY: AtomicBool = AtomicBool::new(false);
/// The tick thread is running.
static TICKING: AtomicBool = AtomicBool::new(false);

pub(super) fn created(shared: &Arc<Shared>) {
    if let Some(e) = asset::unsupported_format(&shared.source, shared.kind) {
        lock(&shared.ctl).fail(e);
        return;
    }
    if shared.kind == Kind::Audio {
        {
            let mut audio = lock(&AUDIO);
            audio.retain(|w| w.strong_count() > 0);
            audio.push(Arc::downgrade(shared));
        }
        if playback_enabled() {
            load_audio(shared);
        }
    }
}

/// The window loop is starting: load audio clips made before it.
pub(super) fn enable() {
    let clips: Vec<Arc<Shared>> = {
        let mut audio = lock(&AUDIO);
        audio.retain(|w| w.strong_count() > 0);
        audio.iter().filter_map(Weak::upgrade).collect()
    };
    for clip in clips {
        load_audio(&clip);
        on_main(move || drive(&clip));
    }
}

/// Read an audio clip's duration on a worker, so tiles know it before they play.
fn load_audio(shared: &Arc<Shared>) {
    let (posters, decoded, effects) = {
        let native = lock(&shared.native);
        let mut c = lock(&shared.ctl);
        let effects = step(&mut c, Event::LoadAudio);
        (native.posters.clone(), native.decoded.clone(), effects)
    };
    ask_posters(shared, &posters, &decoded, effects);
}

/// Whether a poster decode has landed, and with a picture.
#[cfg(test)]
pub(crate) fn test_poster(shared: &Shared) -> Option<bool> {
    let native = lock(&shared.native);
    let posters = lock(&native.posters);
    posters.done.as_ref().map(|(_, d)| matches!(d, Ok((Some(_), _))))
}

/// An app warming the page it shows next: decode the clip's first frame now, so the first frame
/// that draws it already has it. Nothing once a poster or player has started, or for audio.
pub(super) fn preload(shared: &Arc<Shared>) {
    if shared.kind == Kind::Video && MainThreadMarker::new().is_some() {
        park::release_other_videos_keeping_self(shared);
    }
    let (posters, decoded, effects) = {
        let native = lock(&shared.native);
        let mut c = lock(&shared.ctl);
        let effects = step(&mut c, Event::Preload);
        (native.posters.clone(), native.decoded.clone(), effects)
    };
    ask_posters(shared, &posters, &decoded, effects);
}

/// Starts the worker for a load `step` asked for. Call with no clip locks held.
fn ask_posters(shared: &Arc<Shared>, posters: &Arc<Mutex<Posters>>, decoded: &Decoded, effects: Effects<Effect>) {
    for effect in effects {
        if let Effect::AskPoster(at, attempt) = effect {
            request_poster(shared, posters, decoded, at, attempt);
        }
    }
}

struct PosterJob {
    posters: Arc<Mutex<Posters>>,
    clip: Weak<Shared>,
    source: MediaSource,
    headers: Vec<(String, String)>,
    kind: Kind,
    decoded: Decoded,
}

struct PosterPoolState<J> {
    jobs: VecDeque<J>,
    workers: usize,
}

/// Bounded on-demand FIFO worker pool: spawns at most `max_workers` OS threads, exits workers
/// once the queue drains, prunes dead queued jobs on push, and settles stranded jobs without
/// panicking if thread creation fails.
struct PosterPool<J> {
    state: Mutex<PosterPoolState<J>>,
    max_workers: usize,
}

struct WorkerGuard<'a, J: Send + 'static> {
    pool: &'a PosterPool<J>,
    fail: fn(J),
    active: bool,
}

impl<J: Send + 'static> Drop for WorkerGuard<'_, J> {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let stranded: Vec<J> = {
            let mut q = lock(&self.pool.state);
            q.workers = q.workers.saturating_sub(1);
            if q.workers == 0 {
                q.jobs.drain(..).collect()
            } else {
                Vec::new()
            }
        };
        for job in stranded {
            (self.fail)(job);
        }
    }
}

impl<J: Send + 'static> PosterPool<J> {
    const fn new(max_workers: usize) -> Self {
        Self {
            state: Mutex::new(PosterPoolState { jobs: VecDeque::new(), workers: 0 }),
            max_workers,
        }
    }

    fn enqueue(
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
            let limit = self.max_workers.min(std::thread::available_parallelism().map_or(1, |n| n.get())).max(1);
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
        let spawned = spawn(Box::new(move || self.worker_loop(run, fail)));
        if spawned.is_err() {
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
    }

    fn worker_loop(&self, run: fn(J), fail: fn(J)) {
        let mut guard = WorkerGuard { pool: self, fail, active: true };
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

fn run_poster_job(job: PosterJob) {
    let PosterJob { posters, clip, source, headers, kind, decoded } = job;
    // Keep the stream's resource-loader delegate alive until after `generator` drops (tuple
    // fields drop in order), because `AVAssetResourceLoader` holds its delegate weakly.
    let mut opened: Option<(Option<Retained<AVAssetImageGenerator>>, Meta, Option<stream::StreamHandle>)> = None;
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
        let result = objc2::rc::autoreleasepool(|_| {
            if opened.is_none() {
                let (mut asset, meta) = asset::open(&source, &headers, kind, &decoded)?;
                let generator = (kind == Kind::Video).then(|| asset::generator(&asset, Some(POSTER_MAX)));
                let stream = if generator.is_some() { asset.take_handle() } else { None };
                opened = Some((generator, meta, stream));
            }
            let (generator, meta, _) = opened.as_ref().unwrap();
            let frame = match generator {
                Some(g) => Some(asset::image(g, meta.frame_time(meta.frame_index(at)))?),
                None => None,
            };
            Ok((frame, *meta))
        });
        lock(&posters).done = Some((attempt, result));
        let Some(clip) = clip.upgrade() else {
            lock(&posters).busy = false;
            break;
        };
        match kind {
            Kind::Video => clip.wake_windows(),
            Kind::Audio => on_main(move || drive(&clip)),
        }
    }
    if opened.is_some() {
        objc2::rc::autoreleasepool(|_| drop(opened));
    }
}

fn fail_poster_job(job: PosterJob) {
    let PosterJob { posters, clip, kind, .. } = job;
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
    let Some(clip) = clip.upgrade() else { return };
    match kind {
        Kind::Video => clip.wake_windows(),
        Kind::Audio => on_main(move || drive(&clip)),
    }
}

/// Enqueues a clip on the bounded poster worker pool so it opens and decodes the newest
/// requested poster (none for audio), then wakes its windows, or for audio drives it on the
/// main queue. Called only while no player runs, with no clip locks held, so a video's poster
/// may land.
fn request_poster(shared: &Arc<Shared>, posters: &Arc<Mutex<Posters>>, decoded: &Decoded, at: f64, attempt: Attempt) {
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
        |work| std::thread::Builder::new().name("rune-media-poster".into()).spawn(work).map(|_| ()),
        run_poster_job,
        fail_poster_job,
    );
}

/// Applies a handle edit at once on the main thread, so a paused, undrawn video stops (and goes
/// quiet) without waiting for a frame that draws it. Edits from other threads hop to it.
pub(super) fn apply(shared: &Arc<Shared>) {
    if !playback_enabled() || lock(&shared.ctl).failed() {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        let clip = Arc::downgrade(shared);
        on_main(move || {
            if let Some(clip) = clip.upgrade() {
                apply(&clip);
                clip.wake_windows();
            }
        });
        return;
    };
    if shared.kind == Kind::Audio {
        drive(shared);
        return;
    }
    if should_clear_parked_videos(shared) {
        park::release_other_videos(shared);
    }
    // Already being pulled further up this stack (or momentarily locked): schedule a main-queue
    // pass so a `pause()` issued from a waker after `reconcile` still stops and parks the clip.
    let Ok(mut native) = shared.native.try_lock() else {
        let clip = Arc::downgrade(shared);
        on_main(move || {
            if let Some(clip) = clip.upgrade() {
                apply(&clip);
                clip.wake_windows();
            }
        });
        return;
    };
    if native.player.is_none() {
        return;
    }
    let now = rune_core::time::now();
    let (playing, should_park) = {
        let mut c = lock(&shared.ctl);
        if !c.playing() {
            native.pending_recreates = 0;
        }
        turn::reconcile(&mut c, &mut Av::new(shared, &mut native, Some(mtm), None), now);
        let seek_from_play = native.player.as_ref().is_some_and(|p| p.last_seek_from_play);
        (c.playing(), park::evictable_with(&c, seek_from_play, native.pip.phase(), now))
    };
    drop(native);
    // Register paused clips immediately so ones scrolled off screen (never pulled again) are
    // tracked for eviction past `PARKED_PLAYERS` and when another video draws or starts playing.
    if should_park {
        park::park(shared);
    } else if playing {
        park::unpark(shared);
    }
}

/// Main thread: completes an asynchronous `AVPlayer` seek, retrying cancelled or drifted exact
/// seeks and launching any deferred positive playback rate once the target position has landed.
#[allow(unsafe_code)]
pub(super) fn seek_done(shared: &Arc<Shared>, seq: u64, finished: bool) {
    if !playback_enabled() || MainThreadMarker::new().is_none() {
        return;
    }
    let now = rune_core::time::now();
    let mut wake = false;
    {
        let mut native = lock(&shared.native);
        let Some(p) = native.player.as_mut() else { return };
        let Some(o) = p.objects.as_ref() else { return };
        let (ctl_duration, frame_duration, still_playing, failed) = {
            let c = lock(&shared.ctl);
            (c.duration, c.meta.and_then(|m| m.frame), c.playing(), c.failed())
        };
        if failed {
            p.pending_seek = None;
            return;
        }
        // SAFETY: `o.player` and `o.item` are live AVFoundation objects accessed on the main thread.
        let (raw_cur, item_duration) = unsafe { (o.player.currentTime(), asset::seconds(o.item.duration())) };
        let current = if asset::is_numeric(raw_cur) { asset::seconds(raw_cur) } else { f64::NAN };
        let duration = ctl_duration.filter(|d| *d > 0.0).unwrap_or(item_duration);
        match playback::resolve_seek_done(&mut p.pending_seek, seq, finished, current, duration, frame_duration, now) {
            playback::SeekDecision::Ignore => return,
            playback::SeekDecision::Retry { seq, target, exact } => port::issue_seek(shared, &o.player, seq, target, exact),
            playback::SeekDecision::Done { play_after, floor, drifted } => {
                p.playback_floor = playback::PlaybackFloor::new(floor, drifted);
                p.last_raw_item_time = None;
                if play_after.is_some() && still_playing && p.desired_rate > 0.0 {
                    let (rate, is_local) = (p.desired_rate, p.is_local);
                    p.last_resume = Some(now);
                    p.stalls.note_start(floor, now);
                    port::start_native_playback(&o.player, rate, is_local);
                }
                wake = true;
            }
        }
    }
    if wake {
        match shared.kind {
            Kind::Video => shared.wake_windows(),
            Kind::Audio => drive(shared),
        }
    }
}

/// Main thread: carries out the native step once a snap-before-step seek finishes.
pub(super) fn snap_done(shared: &Arc<Shared>, attempt: Attempt, finished: bool) {
    if !playback_enabled() {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let mut native = lock(&shared.native);
    if native.player.is_none() {
        return;
    }
    {
        let mut c = lock(&shared.ctl);
        turn::snap_done(&mut c, &mut Av::new(shared, &mut native, Some(mtm), None), attempt, finished);
    }
    drop(native);
    shared.wake_windows();
}

pub(super) fn is_seeking(shared: &Shared) -> bool {
    if !playback_enabled() {
        return false;
    }
    lock(&shared.ctl).is_seeking()
}

pub(super) fn presented_time(shared: &Shared) -> Option<f64> {
    if shared.kind == Kind::Audio {
        return None;
    }
    let c = lock(&shared.ctl);
    if c.failed() {
        return None;
    }
    c.presented
}

/// Audio, on the main thread: what a live player (`Control::live`) reports now, while it plays.
/// `live`: the player's own position is the one to read (`Control::live`).
#[allow(unsafe_code)]
pub(super) fn live_time(shared: &Shared, live: bool) -> Option<f64> {
    if !live || MainThreadMarker::new().is_none() {
        return None;
    }
    let native = shared.native.try_lock().ok()?;
    if shared.kind != Kind::Audio && !native.pip.is_active() {
        return None;
    }
    let p = native.player.as_ref()?;
    // SAFETY: on the main thread (checked above) under `shared.native` lock; `player` is a live `AVPlayer`.
    let time = asset::seconds(unsafe { p.objects.as_ref()?.player.currentTime() });
    let c = lock(&shared.ctl);
    c.playing().then(|| c.duration.map_or(time, |d| time.clamp(0.0, d)))
}

/// Whether `shared` is a playing video clip that should drain other parked paused video players
/// (with no clip locks held). Fast path returns immediately when `PARKED` is empty.
fn should_clear_parked_videos(shared: &Shared) -> bool {
    if shared.kind != Kind::Video {
        return false;
    }
    let c = lock(&shared.ctl);
    c.playing() && !c.failed()
}

pub(super) fn pull(shared: &Arc<Shared>, surface: &NativeSurface, target: Instant) -> bool {
    if shared.kind == Kind::Video && MainThreadMarker::new().is_some() {
        if should_clear_parked_videos(shared) {
            park::release_other_videos(shared);
        } else {
            // Releasing off-screen paused video players as soon as a different video draws (e.g.
            // entering a virtual list during a dwell timer) gives AVFoundation time to finish
            // async decoder/audio teardown before the incoming clip calls `play()`, while leaving
            // a single paused clip on screen untouched.
            park::release_other_videos_keeping_self(shared);
        }
    }
    let now = rune_core::time::now();
    let mut native = lock(&shared.native);
    let mut c = lock(&shared.ctl);
    let (turn, asked, recreate, resume_at) = {
        let mut av = Av::new(shared, &mut native, None, Some((surface, target)));
        let turn = turn::turn(&mut c, &mut av, now);
        (turn, av.asked, av.recreate, av.resume_at)
    };
    if recreate && !native.pip.pins_player() && c.playing() && !c.failed() && MainThreadMarker::new().is_some() {
        let old = native.player.take();
        if let Some(p) = &old {
            native.pending_recreates = p.stalls.recreates();
        }
        if c.pending.is_none() && let Some(at) = resume_at {
            c.time = c.clamp_time(c.time.max(at));
        }
        step(&mut c, Event::Parked);
        drop(c);
        drop(native);
        park::release_other_videos(shared);
        drop(old);
        shared.wake_windows();
        return true;
    }
    finish(shared, native, c, turn, asked, now)
}

/// The display link draws a playing clip every refresh.
pub(super) fn due(_: &Shared) -> Option<Instant> {
    None
}

/// Poster requests and parking, shared by video pulls and audio drives. Returns whether the
/// clip is playing, seeking or loading (a seek waits for it).
fn finish(
    shared: &Arc<Shared>,
    native: MutexGuard<'_, Native>,
    c: MutexGuard<'_, Control>,
    turn: Turn,
    asked: Option<(f64, Attempt)>,
    now: Instant,
) -> bool {
    match turn {
        Turn::Idle => {
            drop(c);
            if let Some((at, attempt)) = asked {
                let (posters, decoded) = (native.posters.clone(), native.decoded.clone());
                drop(native);
                request_poster(shared, &posters, &decoded, at, attempt);
            }
            false
        }
        Turn::Loading => true,
        Turn::Finished => {
            let seek_from_play = native.player.as_ref().is_some_and(|p| p.last_seek_from_play);
            let (active, should_park) = (c.active(), park::evictable_with(&c, seek_from_play, native.pip.phase(), now));
            drop(c);
            drop(native);
            if should_park { park::park(shared) } else { park::unpark(shared) }
            active
        }
    }
}

/// Audio, on the main thread: take a finished load, make or update the player, follow it to
/// the end, tell the app about changes, and keep the tick going while it plays or seeks.
pub(super) fn drive(shared: &Arc<Shared>) {
    if step_audio(shared) {
        AUDIO_BUSY.store(true, Ordering::SeqCst);
        start_ticking();
    }
    shared.settle(true);
}

/// Returns whether the clip needs ticking.
fn step_audio(shared: &Arc<Shared>) -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    let now = rune_core::time::now();
    // Already being driven further up this stack (a waker that edits the clip).
    let Ok(mut native) = shared.native.try_lock() else { return true };
    let mut c = lock(&shared.ctl);
    let mut av = Av::new(shared, &mut native, Some(mtm), None);
    let turn = turn::turn(&mut c, &mut av, now);
    let asked = av.asked;
    finish(shared, native, c, turn, asked, now)
}

/// Main thread: drive every audio clip that might be playing.
fn tick() {
    let clips: Vec<Arc<Shared>> = {
        let mut audio = lock(&AUDIO);
        audio.retain(|w| w.strong_count() > 0);
        audio.iter().filter_map(Weak::upgrade).collect()
    };
    let mut busy = false;
    for clip in &clips {
        busy |= step_audio(clip);
        clip.settle(true);
    }
    AUDIO_BUSY.store(busy, Ordering::SeqCst);
}

/// A thread that posts `tick` to the main queue every `AUDIO_TICK` while audio is busy.
fn start_ticking() {
    // SeqCst throughout: each side stores one flag, then loads the other.
    if TICKING.swap(true, Ordering::SeqCst) {
        return;
    }
    if std::thread::Builder::new()
        .name("rune-audio-tick".into())
        .spawn(|| {
            loop {
                std::thread::sleep(AUDIO_TICK);
                if !AUDIO_BUSY.load(Ordering::SeqCst) {
                    TICKING.store(false, Ordering::SeqCst);
                    // Something started between the check and the store: keep going if no
                    // other ticker took over.
                    if !AUDIO_BUSY.load(Ordering::SeqCst) || TICKING.swap(true, Ordering::SeqCst) {
                        return;
                    }
                }
                on_main(tick);
            }
        })
        .is_err()
    {
        TICKING.store(false, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests;
