//! AVFoundation: AVPlayer + AVPlayerItemVideoOutput for windows, AVAssetImageGenerator for
//! posters and headless frames, and a bare AVPlayer for audio.

mod asset;
mod audio_tracks;
mod compose;
mod park;
#[cfg(target_os = "macos")]
mod pip;
#[cfg(target_os = "ios")]
mod pip {
    pub(super) use super::pip_state::PipSlot;
    use super::Objects;
    use crate::video::Shared;
    use super::MainThreadMarker;
    use std::sync::Arc;

    /// No-op Picture-in-Picture controller stub on iOS (AppKit/AVKit host view is macOS-only).
    pub(super) struct PipController;

    impl PipController {
        pub(super) fn update_bounds(&self, _: Option<(u32, u32)>) {}
        pub(super) fn teardown(self) {}
    }

    pub(super) fn attach_to_objects(
        _: &Arc<Shared>,
        _: &Arc<PipSlot>,
        _: &mut Objects,
        _: Option<(u32, u32)>,
        _: MainThreadMarker,
    ) -> bool {
        false
    }

    pub(in crate::video) fn can_enter_picture_in_picture(_: &Arc<Shared>) -> bool {
        false
    }

    pub(in crate::video) fn request_picture_in_picture(_: &Arc<Shared>) {}

    pub(in crate::video) fn exit_picture_in_picture(_: &Arc<Shared>) {}

    pub(in crate::video) fn is_picture_in_picture(_: &Shared) -> bool {
        false
    }
}
#[cfg_attr(target_os = "ios", allow(dead_code))]
mod pip_state;
mod playback;
mod port;
mod posters;
mod probe;
mod reader;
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

use super::phases::{Event, step};
use super::turn::{self, Turn};
use super::{Control, Kind, Shared, playback_enabled};
use crate::lock::lock;
use crate::native_surface::{NativeSurface, Orient};
use rune_objc::av_foundation::{
    AVPlayer, AVPlayerItem, AVPlayerItemVideoOutput, AVPlayerLooper, AVQueuePlayer,
};
use rune_objc::core_media::CMTime;
use rune_objc::{AnyObject, Retained};
use port::Av;
#[cfg(test)]
use posters::{PosterDone, PosterJob, PosterPool, fail_poster_job, run_poster_job};
use posters::{Posters, ask_posters, request_poster};
use rune_core::machine::Attempt;
use rune_core::main_queue::on_main;
use rune_core::time::Instant;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

/// Zero-sized witness proving the calling thread is the process main thread.
#[derive(Clone, Copy)]
pub(super) struct MainThreadMarker {
    _not_send_sync: std::marker::PhantomData<*mut ()>,
}

impl MainThreadMarker {
    /// Returns `Some` when called on the main thread (`+[NSThread isMainThread]`).
    #[inline]
    pub(super) fn new() -> Option<Self> {
        rune_objc::foundation::NSThread::is_main_thread()
            .then_some(Self { _not_send_sync: std::marker::PhantomData })
    }
}

/// How often playing audio checks for its end, loops and loading.
const AUDIO_TICK: Duration = Duration::from_millis(50);

#[derive(Default)]
pub(crate) struct Native {
    /// Headless virtual-clock decodes reuse a sequential `AVAssetReader` session (with a
    /// drawn-size-capped `AVAssetImageGenerator` fallback for non-local assets).
    virtual_reader: Option<reader::VirtualReader>,
    pub(super) player: Option<Player>,
    posters: Arc<Mutex<Posters>>,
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
// SAFETY: `virtual_reader` is only accessed under the Shared mutex. Player objects are created,
// used and released on the main thread: pulls and audio ticks run there and `Player`'s drop hops to it.
#[allow(unsafe_code)]
unsafe impl Send for Native {}

pub(super) struct Player {
    // Some until dropped; `Drop` moves the objects to the main thread.
    pub(super) objects: Option<Objects>,
    /// Video: how its buffers turn upright (they ignore the track's `preferredTransform`).
    pub(super) orient: Orient,
    /// Video: non-empty presentation time ranges `[start, end)` of the first video track, used to
    /// detect audio-only gaps while the surface has not shown a picture yet.
    pub(super) picture_ranges: Vec<(f64, f64)>,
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
    /// Latest `looping` intent synced from `Control` once the item is ready.
    pub(super) want_looping: bool,
    /// Set when `AVPlayerLooper` is ineligible or failed, falling back to seek-to-zero restarts.
    pub(super) looper_failed: bool,
    /// Latched when `AVPlayerLooper` advances across a loop seam; drained by `Port::take_loop_wrap`.
    pub(super) loop_wrapped: bool,
    /// Whether audio tracks have been read from the ready `AVPlayerItem`.
    pub(super) audio_tracks_read: bool,
    /// Last `AudioTrackState::request_gen` applied to this player.
    pub(super) applied_audio_track_gen: u64,
}

/// Active (or draining-after-disable) `AVPlayerLooper` and its per-replica video outputs.
pub(super) struct LooperState {
    pub(super) looper: Retained<AVPlayerLooper>,
    /// One `AVPlayerItemVideoOutput` per replica in `looper.loopingPlayerItems` (empty for audio).
    pub(super) outputs: Vec<(Retained<AVPlayerItem>, Retained<AVPlayerItemVideoOutput>)>,
    /// Last observed (or item-transition-projected) `AVPlayerLooper.loopCount`.
    pub(super) loop_count: isize,
    /// Raw pointer address of the last observed `currentItem` replica (`0` before first read).
    pub(super) active_item: usize,
    /// `false` once `disableLooping` has been called; kept alive until teardown or replacement so
    /// the in-flight replica finishes cleanly instead of being evicted on `dealloc`.
    pub(super) active: bool,
}

pub(super) struct Objects {
    /// Same underlying `AVQueuePlayer` instance as `queue`, typed as `AVPlayer` for shared callers.
    pub(super) player: Retained<AVPlayer>,
    pub(super) queue: Retained<AVQueuePlayer>,
    pub(super) item: Retained<AVPlayerItem>,
    /// None for audio.
    pub(super) output: Option<Retained<AVPlayerItemVideoOutput>>,
    /// Whether attached video outputs request `32BGRA` to preserve a track's alpha channel.
    pub(super) has_alpha: bool,
    /// Gapless native looper when `set_looping(true)` is active (or draining after disable).
    pub(super) looper: Option<LooperState>,
    /// `NSNotificationCenter` token for `AVPlayerItemDidPlayToEndTimeNotification`, removed on drop.
    pub(super) end_observer: Option<Retained<AnyObject>>,
    /// Set when `item` posts `AVPlayerItemDidPlayToEndTimeNotification`; cleared on seek/start.
    pub(super) ended: Arc<AtomicBool>,
    /// Keeps an in-memory stream's loader delegate alive while the item can still load.
    pub(super) _stream: Vec<stream::StreamHandle>,
    /// Shared refcounted iOS `AVAudioSessionCategoryPlayback` lease held by `Player::audio`.
    #[cfg(target_os = "ios")]
    pub(super) _ios_session: Option<crate::audio::ios::IosSessionLease>,
    pip: Option<pip::PipController>,
}

impl Player {
    pub(super) fn new(objects: Objects, is_local: bool) -> Self {
        Self {
            objects: Some(objects),
            orient: Orient::UP,
            picture_ranges: Vec::new(),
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
            want_looping: false,
            looper_failed: false,
            loop_wrapped: false,
            audio_tracks_read: false,
            applied_audio_track_gen: 0,
        }
    }
}

impl Drop for Player {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        let Some(objects) = self.objects.take() else { return };
        for stream in &objects._stream {
            stream.cancel();
        }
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
/// A delayed main-queue audio tick is currently scheduled or running.
static TICKING: AtomicBool = AtomicBool::new(false);

pub(super) fn created(shared: &Arc<Shared>) {
    if let Some(audio) = &shared.audio {
        if let Some(e) = compose::validate_paired(&shared.source, &audio.source) {
            lock(&shared.ctl).fail(e);
        }
        return;
    }
    if shared.source.is_live() && !shared.source.is_live_segments() {
        lock(&shared.ctl).fail(stream::LIVE_UNSUPPORTED_ERROR.to_owned());
        return;
    }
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

fn live_audio_clips() -> Vec<Arc<Shared>> {
    let mut audio = lock(&AUDIO);
    audio.retain(|w| w.strong_count() > 0);
    audio.iter().filter_map(Weak::upgrade).collect()
}

/// The window loop is starting: load audio clips made before it.
pub(super) fn enable() {
    for clip in live_audio_clips() {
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

fn schedule_apply(shared: &Arc<Shared>) {
    let clip = Arc::downgrade(shared);
    on_main(move || {
        if let Some(clip) = clip.upgrade() {
            apply(&clip);
            clip.wake_windows();
        }
    });
}

/// Applies a handle edit at once on the main thread, so a paused, undrawn video stops (and goes
/// quiet) without waiting for a frame that draws it. Edits from other threads hop to it.
pub(super) fn apply(shared: &Arc<Shared>) {
    if !playback_enabled() || lock(&shared.ctl).failed() {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        schedule_apply(shared);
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
        schedule_apply(shared);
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
        let mut av = Av::new(shared, &mut native, Some(mtm), None);
        turn::reconcile(&mut c, &mut av, now);
        turn::sync_buffering(&mut c, &av);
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
    shared.settle(true);
}

/// Main thread: completes an asynchronous `AVPlayer` seek, retrying cancelled or drifted exact
/// seeks and launching any deferred positive playback rate once the target position has landed.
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
        let (raw_cur, item_duration) = (o.player.current_time(), asset::seconds(o.item.duration()));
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

pub(super) fn is_buffering(shared: &Shared) -> bool {
    if !playback_enabled() {
        return false;
    }
    let c = lock(&shared.ctl);
    c.playing() && !c.failed() && !c.ended() && c.buffering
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
pub(super) fn live_time(shared: &Shared, live: bool) -> Option<f64> {
    if !live || MainThreadMarker::new().is_none() {
        return None;
    }
    let native = shared.native.try_lock().ok()?;
    if shared.kind != Kind::Audio && !native.pip.is_active() {
        return None;
    }
    let p = native.player.as_ref()?;
    let time = asset::seconds(p.objects.as_ref()?.player.current_time());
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

/// The display link draws a playing clip every refresh. A paused video waiting on an in-flight
/// seek (or an empty non-local playback buffer) backs off to [`playback::PAUSED_SEEK_POLL`];
/// `seek_done` wakes its windows immediately once AVFoundation finishes the seek.
pub(super) fn due(shared: &Shared) -> Option<Instant> {
    let (playing, failed, waiting_seek) = {
        let c = lock(&shared.ctl);
        (c.playing(), c.failed(), c.is_seeking_stage())
    };
    if playing || failed || !waiting_seek {
        return None;
    }
    let native = shared.native.try_lock().ok()?;
    let p = native.player.as_ref()?;
    let has_pending = p.pending_seek.is_some();
    let empty = !p.is_local
        && !has_pending
        && MainThreadMarker::new().is_some()
        && p.objects.as_ref().is_some_and(port::buffer_empty);
    playback::paused_seek_due(p.is_local, has_pending, empty, rune_core::time::now())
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
            let need_chapters = c.opened() && !c.chapters_loaded && !c.failed();
            let need_streams = c.opened() && !c.video_streams_loaded && !c.failed();
            let poster_req = asked.map(|(at, attempt)| (at, attempt, native.posters.clone(), native.decoded.clone()));
            drop(c);
            drop(native);
            if need_chapters {
                super::chapters::spawn_if_needed(shared);
            }
            if need_streams {
                super::stream_info::spawn_if_needed(shared);
            }
            if let Some((at, attempt, posters, decoded)) = poster_req {
                request_poster(shared, &posters, &decoded, at, attempt);
            }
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

const DISPATCH_TIME_NOW: u64 = 0;

#[allow(unsafe_code)]
#[link(name = "System", kind = "dylib")]
// SAFETY: `_dispatch_main_q`, `dispatch_time`, and `dispatch_after_f` are public libdispatch C
// ABI symbols exported by Darwin `libSystem` on macOS and iOS.
unsafe extern "C" {
    static _dispatch_main_q: std::ffi::c_void;
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_after_f(
        when: u64,
        queue: *const std::ffi::c_void,
        context: *mut std::ffi::c_void,
        work: extern "C" fn(*mut std::ffi::c_void),
    );
}

/// Main thread: drive every audio clip that might be playing.
fn tick() {
    // Clear before snapshotting so a `drive()` invoked re-entrantly (for example from a `settle`
    // waker starting a newly created clip) sets `AUDIO_BUSY` back to `true` and is not overwritten
    // by a stale `false`.
    AUDIO_BUSY.store(false, Ordering::SeqCst);
    let mut any_busy = false;
    for clip in &live_audio_clips() {
        // Isolate each clip so a panicking waker in `settle` (or `step_audio`) cannot skip
        // remaining clips or prevent `AUDIO_BUSY` from being republished.
        let Ok(still_busy) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| step_audio(clip)))
        else {
            any_busy = true;
            continue;
        };
        let settled =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| clip.settle(true))).is_ok();
        any_busy |= still_busy || !settled;
    }
    if any_busy {
        AUDIO_BUSY.store(true, Ordering::SeqCst);
    }
}

extern "C" fn tick_trampoline(_: *mut std::ffi::c_void) {
    // Catch panics before returning across `extern "C"` into libdispatch (which would abort), and
    // avoid `eprintln!` here because stderr writes can panic on a closed pipe.
    std::panic::catch_unwind(tick).ok();
    // SeqCst throughout: each side stores one flag, then loads the other.
    if AUDIO_BUSY.load(Ordering::SeqCst) {
        schedule_tick();
        return;
    }
    TICKING.store(false, Ordering::SeqCst);
    // Something started between the check and the store: re-arm if no other caller took over.
    if AUDIO_BUSY.load(Ordering::SeqCst) && !TICKING.swap(true, Ordering::SeqCst) {
        schedule_tick();
    }
}

#[allow(unsafe_code)]
fn schedule_tick() {
    let delta = i64::try_from(AUDIO_TICK.as_nanos()).unwrap_or(i64::MAX);
    // SAFETY: `dispatch_time` accepts `DISPATCH_TIME_NOW` and any signed nanosecond delta;
    // `_dispatch_main_q` is libdispatch's process-lifetime main queue; `tick_trampoline` ignores
    // its null context pointer and catches panics before returning across the C ABI.
    unsafe {
        let when = dispatch_time(DISPATCH_TIME_NOW, delta);
        dispatch_after_f(
            when,
            &raw const _dispatch_main_q,
            std::ptr::null_mut(),
            tick_trampoline,
        );
    }
}

/// Arms `tick` on the main dispatch queue after `AUDIO_TICK` if no tick is already scheduled.
fn start_ticking() {
    // SeqCst throughout: each side stores one flag, then loads the other.
    if !TICKING.swap(true, Ordering::SeqCst) {
        schedule_tick();
    }
}

#[cfg(test)]
mod tests;
