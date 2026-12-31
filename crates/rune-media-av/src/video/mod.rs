//! Media playback: a cheap, cloneable [`Player`] handle for video drawn into a
//! [`NativeSurface`], or for audio with no element at all.
//!
//! The handle only records intent (play, pause, seek, rate, looping, muted).
//!
//! Video: each frame that draws the element reconciles that intent with the platform player on
//! the UI thread and pulls the frame for the frame's presentation time, so a paused or hidden
//! video costs nothing per frame. On macOS and iOS, AVPlayer + AVPlayerItemVideoOutput pull
//! IOSurface-backed `CVPixelBuffer`s for the display link's target time, zero-copy. Until a
//! video first plays, and after its player is parked, it shows a poster frame decoded on a
//! worker thread, with no player or decoder session held.
//!
//! Audio ([`Player::audio`]): no surface and no frames. In a window, edits apply on the main
//! thread at once, and a 20 Hz main-queue tick runs only while some clip plays, loads to play
//! or seeks, to notice the end, loop and loading. Nothing redraws for it: apps read
//! [`Player::time`] on their own frames (see [`Player::set_waker`]).
//!
//! Headless runs (virtual clock) never create a player and never make sound. Video decodes the
//! frame at its virtual time synchronously, so `--snap` and `--frames` are deterministic: time
//! starts on the first frame that draws the element after `play`, and advances by the runtime
//! clock times `rate`. Audio opens synchronously on the first read of its state, duration or
//! time (or on a frame once it plays), and its time follows the clock of the runtime stepping
//! on the thread that made it, from the first frame or edit after `play`: pausing, seeking,
//! rate, looping and the end (which wakes the app's waker) all as in a window, silently.
//!
//! On Windows, Media Foundation decodes on a thread per clip, on the GPU where it can, into
//! shared NV12 textures Rune samples in place; WASAPI plays the sound (`windows`).
//!
//! On Linux, GStreamer 1.0 (`playbin3`/`playbin` + `appsink`, loaded at runtime via `dlopen`)
//! decodes video into NV12 or BGRA frames pushed to [`NativeSurface`] and plays audio through the
//! system audio sink (`linux`). No GStreamer development headers are needed at build time;
//! install `gstreamer1.0` and `gst-plugins-base`/`good`/`bad`/`libav` at runtime for codec
//! support. Missing runtime libraries fail cleanly with [`PlayerState::Failed`].
//!
//! On Android, `MediaExtractor` + hardware `MediaCodec` + `ImageReader` (`YUV_420_888`) decode
//! video frames into [`NativeSurface`] and `AudioTrack` plays audio (`android`), bridged through
//! `dev.rune.RuneMediaPlayer`.
//!
//! On the web, with `web-video`, the browser handles decoding and audio output, and a detached
//! `<video>` feeds decoded pictures to the GPU. Same-origin or CORS-enabled URLs are supported;
//! custom headers are not, and audible playback typically needs a user gesture.
//!
//! Other platforms report [`PlayerState::Failed`] and leave the video surface empty (transparent unless given an explicit fill).

#[cfg(any(target_os = "android", test))]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod android;
#[cfg(target_os = "android")]
use self::android as backend;
mod audio_track;
#[cfg(test)]
mod audio_track_tests;
#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
mod chapters;
mod control;
#[cfg(all(
    any(
        all(target_os = "macos", feature = "macos-media"),
        all(target_os = "ios", feature = "ios-media"),
        all(target_os = "windows", feature = "windows-media"),
        all(test, not(target_family = "wasm")),
    ),
    feature = "ogg-audio"
))]
#[cfg_attr(
    not(any(
        all(target_os = "macos", feature = "macos-media"),
        all(target_os = "ios", feature = "ios-media"),
        all(target_os = "windows", feature = "windows-media"),
    )),
    allow(dead_code)
)]
mod foreign;
mod grade;
#[cfg(test)]
mod grade_tests;
#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) mod linux;
#[cfg(target_os = "linux")]
use self::linux as backend;
#[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media")))]
mod macos;
#[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media")))]
use macos as backend;
#[cfg(any(all(target_os = "windows", feature = "windows-media"), target_os = "linux", test))]
pub(crate) mod nv12;
#[cfg(any(all(target_os = "windows", feature = "windows-media"), test))]
mod pcm;
#[cfg(any(all(target_os = "windows", feature = "windows-media"), test))]
#[cfg_attr(not(all(target_os = "windows", feature = "windows-media")), allow(dead_code))]
mod playout;
#[cfg_attr(not(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"))), allow(dead_code))]
mod phases;
mod live;
mod live_segments;
mod player;
mod probe;
mod source;
#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
mod stream_info;
mod text_track;
mod thumbnails;
#[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), test))]
#[cfg_attr(not(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"))), allow(dead_code))]
mod turn;
#[cfg_attr(not(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"))), allow(dead_code))]
mod virtual_plan;
#[cfg(not(any(
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "ios", feature = "ios-media"),
    all(target_os = "windows", feature = "windows-media"),
    target_os = "linux",
    target_os = "android",
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio")
)))]
mod unsupported;
#[cfg(not(any(
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "ios", feature = "ios-media"),
    all(target_os = "windows", feature = "windows-media"),
    target_os = "linux",
    target_os = "android",
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio")
)))]
use unsupported as backend;
mod waker;
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"), test))]
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio")), allow(dead_code))]
mod web;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
use self::web as backend;
#[cfg(all(target_os = "windows", feature = "windows-media"))]
mod windows;
#[cfg(all(target_os = "windows", feature = "windows-media"))]
use self::windows as backend;
#[cfg(all(target_os = "windows", not(feature = "windows-media")))]
mod windows {
    use super::Shared;
    use crate::native_surface::NativeSurface;
    use std::sync::Arc;

    /// Stub handle exposed on Windows when `windows-media` is disabled so `rune`'s Win32 video
    /// layer bridge compiles without Media Foundation or WASAPI bindings.
    #[doc(hidden)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct LayerSurface {
        /// Unique among the process's layers, never 0.
        pub id: u64,
        pub handle: usize,
    }

    /// Stub layer status returned on Windows when `windows-media` is disabled.
    #[doc(hidden)]
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct LayerStatus {
        pub surface: Option<LayerSurface>,
        pub showing: bool,
        pub running: bool,
        pub refused: bool,
    }

    pub(crate) fn layer(_: &Arc<Shared>, _: Option<(u32, u32)>) -> LayerStatus {
        LayerStatus { refused: true, ..LayerStatus::default() }
    }

    pub(crate) fn layer_showing(_: &Arc<Shared>, _: (u32, u32)) -> bool {
        false
    }

    pub(crate) fn unlayer(_: &Arc<Shared>, _: &NativeSurface) {}
}

pub use audio_track::AudioTrackInfo;
pub use chapters::Chapter;
pub(crate) use control::Control;
pub use control::fold;
pub use control::fold_unpulled;
pub(crate) use control::Meta;
pub(crate) use control::Pending;
pub use control::Pulled;
pub(crate) use control::Seek;
pub use control::DecodePath;
pub use control::Shared;
pub use control::Snapshot;
#[doc(hidden)]
pub use grade::{GraderSend, PlayerGrader, PlayerGraderBackend, any_grade_active, new_player_grader};
pub use grade::{GradeCadence, MAX_GRADE_OUTPUT_SCALE, MAX_GRADE_SUBFRAMES, MIN_GRADE_OUTPUT_SCALE};
pub use player::Clock;
pub use player::Kind;
pub use player::Player;
pub use player::PlayerState;
pub use player::Video;
pub use probe::MediaInfo;
pub use probe::probe_media;
pub use live::LiveStreamError;
pub use live::LiveStreamWriter;
pub use live_segments::LiveSegmentFormat;
pub use live_segments::LiveSegmentWriter;
pub use source::ByteStream;
pub use source::MediaRequest;
pub use source::MediaSource;
pub use source::MediaStream;
pub use source::ReadCancel;
pub use source::ReadCancelGuard;
pub use source::TrackSource;
pub use stream_info::AudioStreamInfo;
pub use stream_info::ColorPrimaries;
pub use stream_info::ColorRange;
pub use stream_info::ColorTransfer;
pub use stream_info::ContentLightLevel;
pub use stream_info::DolbyVisionInfo;
pub use stream_info::HdrMetadata;
pub use stream_info::MasteringDisplayInfo;
pub use stream_info::MatrixCoefficients;
pub use stream_info::VideoColorInfo;
pub use stream_info::VideoStreamInfo;
pub use text_track::SubtitleAlign;
pub use text_track::SubtitleBorderStyle;
pub use text_track::SubtitleCue;
pub use text_track::SubtitleFade;
pub use text_track::SubtitleMargins;
pub use text_track::SubtitlePosition;
pub use text_track::SubtitleRun;
pub use text_track::SubtitleStyle;
pub use thumbnails::Thumbnail;
pub use thumbnails::ThumbnailPrecision;
pub use thumbnails::ThumbnailRequest;
pub use thumbnails::Thumbnails;
pub(crate) use waker::WakerSlot;
#[cfg(target_os = "android")]
#[doc(hidden)]
pub use self::android::bridge as android_bridge;
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use self::windows::{LayerStatus, LayerSurface};
use crate::native_surface::{ByteFrame, NativeSurface};
use rune_core::time::Instant;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, Weak};

/// Fallback seconds per frame for internal snapping when a stream reports no positive rate.
pub(crate) const DEFAULT_FRAME: f64 = 1.0 / 30.0;

#[doc(hidden)]
pub use crate::native_surface::WAKE_MIN;

/// Parameters for one virtual-clock video frame decode.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(not(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"))), allow(dead_code))]
pub(crate) struct VirtualFrameRequest {
    /// Target presentation timestamp in seconds (the middle of the requested frame).
    pub at: f64,
    /// Nominal seconds per frame from clip metadata.
    pub frame_step: f64,
    /// Surface drawn pixel bounds `(width, height)`, or `None` for uncapped natural resolution.
    pub drawn_px: Option<(u32, u32)>,
}

/// Decoded virtual-clock picture returned by a platform backend.
#[cfg_attr(
    not(any(
        all(target_os = "macos", feature = "macos-media"),
        all(target_os = "ios", feature = "ios-media"),
        all(target_os = "windows", feature = "windows-media"),
        target_os = "linux",
        target_os = "android"
    )),
    allow(dead_code)
)]
pub(crate) enum VirtualPicture {
    Bytes {
        frame: ByteFrame,
        orient: crate::native_surface::Orient,
    },
    #[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media")))]
    PixelBuffer {
        buffer: crate::native_surface::macos::PixelBuffer,
        orient: crate::native_surface::Orient,
    },
}

impl VirtualPicture {
    pub(crate) fn max_side(&self) -> u32 {
        match self {
            Self::Bytes { frame, .. } => frame.width.max(frame.height),
            #[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media")))]
            Self::PixelBuffer { buffer, .. } => buffer.size().map_or(0, |[w, h]| w.max(h)),
        }
    }

    pub(crate) fn push_to(self, surface: &NativeSurface, id: u64) -> Result<(), String> {
        match self {
            Self::Bytes { frame, orient } => surface.push_bytes_oriented(frame, id, orient),
            #[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media")))]
            Self::PixelBuffer { buffer, orient } => surface.push_oriented(buffer, id, orient),
        }
    }
}

/// Opens a source into the facts a player needs, or says why it can't.
type Probe = fn(&mut backend::Native, &MediaSource, &[(String, String)], Kind) -> Result<Meta, String>;

/// Decodes the picture at a virtual-clock request, with its media presentation timestamp.
type Decode = fn(&mut backend::Native, &MediaSource, &[(String, String)], VirtualFrameRequest) -> Result<(VirtualPicture, f64), String>;

/// Windows: shows a clip's video in a compositor layer, or (None) asks for none.
#[cfg(target_os = "windows")]
type LayerFn = fn(&Arc<Shared>, Option<(u32, u32)>) -> LayerStatus;

/// The platform player's entry points that a window reaches through a clip it draws, called through
/// the clip so that only an app that makes a [Player] links them (the decoder, the audio
/// stream, Media Foundation): a window links this module's code whether or not it ever draws video.
pub(crate) struct Backend {
    probe: Probe,
    decode: Decode,
    drive: fn(&Arc<Shared>),
    pull: fn(&Arc<Shared>, &NativeSurface, Instant) -> bool,
    due: fn(&Shared) -> Option<Instant>,
    #[cfg(target_os = "windows")]
    layer: LayerFn,
    #[cfg(target_os = "windows")]
    layer_showing: fn(&Arc<Shared>, (u32, u32)) -> bool,
    #[cfg(target_os = "windows")]
    unlayer: fn(&Arc<Shared>, &NativeSurface),
}

static BACKEND: Backend = Backend {
    probe: backend::probe,
    decode: backend::decode,
    drive: backend::drive,
    pull: backend::pull,
    due: backend::due,
    #[cfg(target_os = "windows")]
    layer: windows::layer,
    #[cfg(target_os = "windows")]
    layer_showing: windows::layer_showing,
    #[cfg(target_os = "windows")]
    unlayer: windows::unlayer,
};

/// Windows: shows shared's video in a compositor layer, or (None) asks for none.
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub fn layer(shared: &Arc<Shared>, ask: Option<(u32, u32)>) -> LayerStatus { (shared.backend.layer)(shared, ask) }

/// Windows: read-only check of whether shared's video is still running and showing on its
/// compositor layer at `size`, without changing the decoder's ask or layer state.
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub fn layer_showing(shared: &Arc<Shared>, size: (u32, u32)) -> bool { (shared.backend.layer_showing)(shared, size) }

/// Windows: takes shared's video out of its compositor layer, back to surface.
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub fn unlayer(shared: &Arc<Shared>, surface: &NativeSurface) { (shared.backend.unlayer)(shared, surface) }

/// Coordinates one-shot live playback activation (`enable_playback`) with lazy backend hook
/// registration (`register_enable_hook`) so:
/// 1. Binaries that never construct a [`Player`] never statically reference `backend::enable()`.
/// 2. Regardless of call order or concurrent races between `enable_playback()` and the first
///    `Player::create`, the registered backend hook runs **strictly once** once both have happened.
struct PlaybackGate {
    enabled: AtomicBool,
    ran: AtomicBool,
    hook: OnceLock<fn()>,
}

impl PlaybackGate {
    const fn new() -> Self {
        Self {
            enabled: AtomicBool::new(false),
            ran: AtomicBool::new(false),
            hook: OnceLock::new(),
        }
    }

    #[inline]
    fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    #[inline]
    fn register(&self, hook: fn()) {
        if self.hook.get().is_some() {
            return;
        }
        self.register_cold(hook);
    }

    #[cold]
    #[inline(never)]
    fn register_cold(&self, hook: fn()) {
        let _ = self.hook.get_or_init(|| hook);
        // Pairs with the `SeqCst` fence in `enable()` so at least one side observes both
        // `enabled == true` and `hook == Some(...)` under concurrent execution.
        std::sync::atomic::fence(Ordering::SeqCst);
        self.try_run();
    }

    fn enable(&self) {
        self.enabled.store(true, Ordering::Release);
        std::sync::atomic::fence(Ordering::SeqCst);
        self.try_run();
    }

    fn try_run(&self) {
        if !self.ran.load(Ordering::Acquire)
            && self.enabled.load(Ordering::Acquire)
            && let Some(&hook) = self.hook.get()
            && !self.ran.swap(true, Ordering::AcqRel)
        {
            hook();
        }
    }
}

/// Set once a window event loop runs. Until then (headless runs, tests) no player is created.
static PLAYBACK_GATE: PlaybackGate = PlaybackGate::new();

#[inline]
pub(super) fn register_enable_hook() {
    PLAYBACK_GATE.register(backend::enable);
}

/// Called by the windowed shell before its event loop starts.
#[doc(hidden)]
pub fn enable_playback() {
    PLAYBACK_GATE.enable();
}

#[doc(hidden)]
pub fn playback_enabled() -> bool {
    PLAYBACK_GATE.is_enabled()
}

/// Whether this build includes the iOS AVFoundation media backend (`ios-media`).
#[cfg(target_os = "ios")]
#[doc(hidden)]
pub const IOS_MEDIA_ENABLED: bool = cfg!(feature = "ios-media");

impl crate::native_surface::SurfaceVideoSource for Shared {
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }

    fn pull(
        self: Arc<Self>,
        surface: &NativeSurface,
        clock: Clock,
        wake: &Arc<rune_core::live::Wake>,
        drawn_px: Option<(u32, u32)>,
    ) -> Pulled {
        Shared::pull(&self, surface, clock, wake, drawn_px)
    }

    fn fold_unpulled(&self, signature: u64, surface_key: usize) -> u64 {
        fold(signature, crate::lock::lock(&self.ctl).generation, surface_key)
    }

    fn snapshot(&self) -> Snapshot {
        Shared::snapshot(self)
    }

    #[cfg(target_os = "linux")]
    fn note_surface_submitted(&self, frame_id: u64) {
        linux::note_surface_submitted(self, frame_id);
    }
}

#[doc(hidden)]
pub fn surface_shared(surface: &NativeSurface) -> Option<Arc<Shared>> {
    let source = surface.video_source()?;
    let any: Arc<dyn std::any::Any + Send + Sync> = source;
    any.downcast::<Shared>().ok()
}

rune_core::tls::thread_local! {
    /// Headless: the clock of the runtime stepping on this thread (also read by `recorder`).
    static HEADLESS_CLOCK: std::cell::Cell<Option<f64>> = const { std::cell::Cell::new(None) };
}

rune_core::tls::thread_local! {
    /// Headless: audio clips made on this thread that follow [`HEADLESS_CLOCK`].
    static HEADLESS_AUDIO: std::cell::RefCell<Vec<Weak<Shared>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Set on the first headless [`Player::audio`] creation so apps that never make an audio player do
/// not link `Shared::follow_clock`, `Shared::open_now`, or container metadata parsers through
/// [`headless_frame`] (mirroring `recorder::HEADLESS_HOOKS`).
static HEADLESS_AUDIO_HOOK: OnceLock<fn()> = OnceLock::new();

pub(super) fn register_headless_audio(shared: &Arc<Shared>) {
    let _ = HEADLESS_AUDIO_HOOK.get_or_init(|| follow_headless_audio);
    HEADLESS_AUDIO.with_borrow_mut(|audio| audio.push(Arc::downgrade(shared)));
}

fn follow_headless_audio() {
    let clips: Vec<Arc<Shared>> = HEADLESS_AUDIO.with_borrow_mut(|audio| {
        audio.retain(|w| w.strong_count() > 0);
        audio.iter().filter_map(Weak::upgrade).collect()
    });
    for clip in clips {
        clip.follow_clock();
    }
}

/// A headless runtime starts a frame at `clock`: audio clips made on this thread follow it,
/// and the app's waker hears one end.
#[doc(hidden)]
pub fn headless_frame(clock: f64) {
    HEADLESS_CLOCK.with(|c| c.set(Some(clock)));
    if let Some(follow) = HEADLESS_AUDIO_HOOK.get() {
        follow();
    }
}

/// A new runtime on this thread starts its clock at 0, replacing an earlier runtime's.
#[doc(hidden)]
pub fn headless_reset() {
    HEADLESS_CLOCK.with(|c| c.set(Some(0.0)));
}

/// Never panics, so destructors can ask (`None` while the thread's storage is torn down).
pub(crate) fn headless_clock() -> Option<f64> {
    HEADLESS_CLOCK.try_with(std::cell::Cell::get).ok().flatten()
}

#[cfg(test)]
mod clock_tests;
#[cfg(test)]
mod live_segments_tests;
#[cfg(test)]
mod live_tests;
#[cfg(test)]
mod probe_tests;
#[cfg(test)]
#[path = "source_tests.rs"]
mod source_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod thumbnails_tests;
#[cfg(test)]
mod tracks_tests;
#[cfg(test)]
#[cfg(not(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"))))]
#[path = "macos/pip_state.rs"]
#[allow(dead_code)]
mod mac_pip_state;
#[cfg(test)]
#[cfg(not(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"))))]
#[path = "macos/playback.rs"]
#[allow(dead_code)]
mod mac_playback;
#[cfg(test)]
#[cfg(not(all(target_os = "windows", feature = "windows-media")))]
#[path = "windows/machine.rs"]
#[allow(dead_code)]
mod win_machine;
#[cfg(test)]
#[cfg(not(all(target_os = "windows", feature = "windows-media")))]
#[path = "windows/audio/endpoint.rs"]
#[allow(dead_code)]
mod win_audio_endpoint;

#[cfg(test)]
mod playback_gate_tests {
    use super::PlaybackGate;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn register_before_enable_runs_hook_strictly_once() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        fn hook() {
            CALLS.fetch_add(1, Ordering::SeqCst);
        }
        CALLS.store(0, Ordering::SeqCst);

        let gate = PlaybackGate::new();
        assert!(!gate.is_enabled());
        gate.register(hook);
        gate.register(hook);
        assert!(!gate.is_enabled());
        assert_eq!(CALLS.load(Ordering::SeqCst), 0);

        gate.enable();
        assert!(gate.is_enabled());
        assert_eq!(CALLS.load(Ordering::SeqCst), 1);

        gate.enable();
        gate.register(hook);
        assert_eq!(CALLS.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn enable_before_register_runs_hook_strictly_once() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        fn hook() {
            CALLS.fetch_add(1, Ordering::SeqCst);
        }
        CALLS.store(0, Ordering::SeqCst);

        let gate = PlaybackGate::new();
        gate.enable();
        gate.enable();
        assert!(gate.is_enabled());
        assert_eq!(CALLS.load(Ordering::SeqCst), 0);

        gate.register(hook);
        assert_eq!(CALLS.load(Ordering::SeqCst), 1);

        gate.register(hook);
        gate.enable();
        assert_eq!(CALLS.load(Ordering::SeqCst), 1);
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn concurrent_register_and_enable_runs_hook_strictly_once() {
        use std::sync::{Arc, Barrier};

        static CALLS: AtomicUsize = AtomicUsize::new(0);
        fn hook() {
            CALLS.fetch_add(1, Ordering::SeqCst);
        }

        for iter in 0..200 {
            CALLS.store(0, Ordering::SeqCst);
            let gate = Arc::new(PlaybackGate::new());
            let barrier = Arc::new(Barrier::new(4));
            let mut handles = Vec::with_capacity(4);
            for role in 0..4 {
                let g = Arc::clone(&gate);
                let b = Arc::clone(&barrier);
                handles.push(std::thread::spawn(move || {
                    b.wait();
                    if role % 2 == 0 {
                        g.register(hook);
                    } else {
                        g.enable();
                    }
                }));
            }
            for h in handles {
                h.join().expect("gate race thread");
            }
            assert!(gate.is_enabled(), "iter {iter}: gate must be enabled");
            assert_eq!(
                CALLS.load(Ordering::SeqCst),
                1,
                "iter {iter}: enable hook must run strictly once across concurrent callers",
            );
        }
    }
}
