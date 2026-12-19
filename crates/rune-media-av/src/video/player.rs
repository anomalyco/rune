//! A clip's handle: what an app calls to play, pause, seek and read state.

pub use crate::native_surface::PlayerState;
#[doc(hidden)]
pub use crate::native_surface::{Clock, Kind};

use super::control::{Control, Shared};
use super::phases::{Event, step};
use super::MediaRequest;
use super::source::{MediaSource, MediaStream};
use super::{BACKEND, HEADLESS, WakerSlot, backend, headless_clock, playback_enabled};
use crate::lock::lock;
use crate::native_surface::NativeSurface;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, MutexGuard};

/// A video or audio clip. Clones share one player; dropping the last clone (and, for video,
/// every element showing it) stops and frees it. Video starts muted; audio starts unmuted.
///
/// ```no_run
/// # mod rune {
/// #     pub use rune_media_av::Player;
/// #     pub enum SurfaceFit { Fit }
/// #     pub struct El;
/// #     impl El {
/// #         pub fn w(self, _: f32) -> Self { self }
/// #         pub fn h(self, _: f32) -> Self { self }
/// #         pub fn video(self, _: &Player, _: SurfaceFit) -> Self { self }
/// #     }
/// #     pub fn el() -> El { El }
/// # }
/// let clip = rune::Player::file("capture.mov");
/// clip.set_looping(true);
/// clip.play();
/// // In a view: size the element to the clip's aspect ratio once it is known.
/// let (w, h) = clip.natural_size().unwrap_or((16, 9));
/// let player = rune::el().w(480.0).h(480.0 * h as f32 / w as f32)
///     .video(&clip, rune::SurfaceFit::Fit);
///
/// let tap = rune::Player::audio("sounds/tap.m4a");
/// tap.play(); // audible: audio isn't muted
/// let progress = tap.time() / tap.duration().unwrap_or(1.0);
/// ```
#[derive(Clone)]
pub struct Player {
    pub(super) surface: NativeSurface,
    pub(super) shared: Arc<Shared>,
}

/// [`Player`], named for the element builder it pairs with (`El::video`).
pub type Video = Player;

impl std::fmt::Debug for Player {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let c = lock(&self.shared.ctl);
        f.debug_struct("Player")
            .field("kind", &self.shared.kind)
            .field("source", &self.shared.source)
            .field("state", &c.state())
            .field("time", &c.time)
            .finish_non_exhaustive()
    }
}

impl Player {
    /// A video, muted.
    pub fn new(source: MediaSource) -> Self {
        Self::create(source, Kind::Video, Vec::new(), false)
    }
    /// A local movie file (mp4, mov; H.264 or HEVC), muted.
    pub fn file(path: impl Into<PathBuf>) -> Self {
        Self::new(MediaSource::File(path.into()))
    }
    /// A video at an `http(s)://` or `file://` URL, muted.
    pub fn url(url: impl Into<String>) -> Self {
        Self::new(MediaSource::Url(url.into()))
    }
    /// A video from an in-memory byte stream ([MediaStream]), muted. The container plays from
    /// its bytes directly, with no temporary file. See [`Player::audio_stream`] for sound.
    ///
    /// ```no_run
    /// use rune_media_av::{MediaStream, Player};
    /// use std::sync::Arc;
    ///
    /// let bytes: Arc<[u8]> = Arc::from(std::fs::read("clip.mp4").unwrap());
    /// let clip = Player::stream(MediaStream::from_bytes(bytes, "video/mp4", "mp4"));
    /// clip.play();
    /// ```
    pub fn stream(stream: impl Into<MediaStream>) -> Self {
        Self::new(MediaSource::Stream(stream.into()))
    }
    /// On web (`wasm32`, with `web-video`), a live video player bound to a browser `MediaStream`
    /// (for example from `navigator.mediaDevices.getUserMedia` or `RTCPeerConnection.ontrack`) via
    /// `HTMLMediaElement.srcObject`.
    ///
    /// Typed as [`wasm_bindgen::JsValue`] (matching [`Player::js_element`]) so Rune's public API
    /// does not pin callers to a specific `web-sys` version, while keeping [`MediaSource`]
    /// unchanged. The stream must contain at least one live video track (`getVideoTracks()`
    /// returning a track with `readyState == "live"`); passing `null`, `undefined`, a primitive, a
    /// non-`MediaStream` value, or a `MediaStream` with zero live video tracks (such as an
    /// audio-only, empty, or already-ended stream) yields a player in [`PlayerState::Failed`]
    /// immediately (matching every other `Player` constructor) without waiting for the load
    /// timeout.
    ///
    /// The player starts muted and paused (matching [`Player::new`]); call [`play`](Self::play) to
    /// begin playback and [`set_muted`](Self::set_muted)`(false)` to hear remote audio. Live
    /// streams have no finite length ([`duration`](Self::duration) returns `None`),
    /// [`time`](Self::time) follows the underlying `<video>` element, and [`seek`](Self::seek),
    /// [`seek_fast`](Self::seek_fast), [`step`](Self::step), and
    /// [`set_looping`](Self::set_looping) are no-ops. Frames flow through the existing
    /// `requestVideoFrameCallback` GPU upload path without CPU pixel readback.
    ///
    /// When the stream becomes inactive or all of its video tracks end, the player transitions to
    /// [`PlayerState::Ended`] (non-restartable) and stops uploading frames. Transient
    /// `MediaStreamTrack` `mute`/`unmute` events keep the player in [`PlayerState::Playing`]
    /// holding the last frame so playback resumes automatically on `unmute`.
    ///
    /// The caller owns the `MediaStream` and its `MediaStreamTrack` lifetimes. Dropping the player
    /// (and every element displaying it) detaches listeners and clears `video.srcObject = null`,
    /// without calling `track.stop()` or `URL.revokeObjectURL`.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
    pub fn web_media_stream(stream: wasm_bindgen::JsValue) -> Self {
        backend::create_media_stream(stream)
    }
    /// On web (`wasm32`, with `web-video`), a video player backed by a detached `<video>` element
    /// handed to `attach` before `src` is assigned (so callers can check `canPlayType` and attach
    /// `hls.js` or a custom `MediaSource` while keeping Rune's GPU frame upload, transport
    /// controls, Picture-in-Picture, and WebVTT captions).
    ///
    /// Typed as [`wasm_bindgen::JsValue`] (matching [`Player::js_element`]) so the API does not
    /// pin a `web-sys` version. The element is created lazily once playback is enabled (when
    /// drawn, preloaded, played, or read via [`Player::js_element`]) with
    /// `crossOrigin = "anonymous"`, `preload = "metadata"`, and `playsinline` set, and `attach`
    /// runs at most once with no player locks held (not called if dropped before creation).
    ///
    /// Return `Some(cleanup)` to run a teardown callback (such as `hls.destroy()`) when the last
    /// handle and displaying element drop, or when the element fails or is replaced; return `None`
    /// otherwise. Starts muted and paused; teardown clears both `srcObject` and `src`.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
    pub fn web_custom(
        attach: impl FnOnce(wasm_bindgen::JsValue) -> Option<Box<dyn FnOnce()>> + 'static,
    ) -> Self {
        backend::create_custom(attach)
    }
    /// A video-only player (no audio track opened or routed), permanently muted.
    ///
    /// Useful for silent previews, looping backgrounds, or video-only feeds where the backend
    /// should never probe or open a system audio output device.
    pub fn video_only(source: impl Into<MediaSource>) -> Self {
        Self::create(source.into(), Kind::Video, Vec::new(), true)
    }
    /// An audio clip (mp3, m4a/AAC, wav, aiff, flac; Ogg Vorbis, Ogg Opus and WebM Opus with
    /// the default `ogg-audio` feature) from a path or URL, unmuted. It plays without any
    /// element, draws nothing and pulls no frames.
    pub fn audio(source: impl Into<MediaSource>) -> Self {
        Self::create(source.into(), Kind::Audio, Vec::new(), false)
    }
    /// An in-memory audio clip from a byte stream ([MediaStream]), unmuted, playing without an
    /// element like [`Player::audio`] and with no temporary file.
    ///
    /// ```no_run
    /// use rune_media_av::{MediaStream, Player};
    /// use std::sync::Arc;
    ///
    /// let bytes: Arc<[u8]> = Arc::from(std::fs::read("sound.wav").unwrap());
    /// let clip = Player::audio_stream(MediaStream::from_bytes(bytes, "audio/wav", "wav"));
    /// clip.play();
    /// ```
    pub fn audio_stream(stream: impl Into<MediaStream>) -> Self {
        Self::create(MediaSource::Stream(stream.into()), Kind::Audio, Vec::new(), false)
    }
    /// A URL to open with request headers: `Player::request(url).header(name, value).audio()`
    /// (or `.video()` / `.video_only()`). See [`MediaRequest`](super::MediaRequest).
    pub fn request(url: impl Into<String>) -> MediaRequest {
        MediaRequest::new(url)
    }

    pub(super) fn create(
        source: MediaSource,
        kind: Kind,
        headers: Vec<(String, String)>,
        video_only: bool,
    ) -> Self {
        let video_only = video_only && kind == Kind::Video;
        let ctl = Control {
            muted: kind == Kind::Video || video_only,
            kind,
            video_only,
            ..Control::default()
        };
        let shared = Arc::new(Shared {
            source,
            headers,
            kind,
            video_only,
            ctl: Mutex::new(ctl),
            wakes: Mutex::new(Vec::new()),
            waker: WakerSlot::default(),
            notified: AtomicU64::new(0),
            native: Mutex::new(backend::Native::default()),
            backend: &BACKEND,
        });
        super::register_enable_hook();
        backend::created(&shared);
        if kind == Kind::Audio && !playback_enabled() {
            HEADLESS.with_borrow_mut(|h| h.audio.push(Arc::downgrade(&shared)));
        }
        Self { surface: NativeSurface::with_video_source(shared.clone()), shared }
    }

    pub fn source(&self) -> &MediaSource {
        &self.shared.source
    }
    /// Whether this is an audio-only player from [`Player::audio`].
    pub fn is_audio(&self) -> bool {
        self.shared.kind == Kind::Audio
    }
    /// Whether this is a video-only player from [`Player::video_only`] or
    /// [`MediaRequest::video_only`].
    pub fn is_video_only(&self) -> bool {
        self.shared.video_only
    }

    /// Decode the first frame now, off the main thread, so the first frame that draws this clip
    /// shows it rather than an empty box: for the page an app expects to show next. Headless
    /// runs decode frames as they draw, so there it does nothing.
    pub fn preload(&self) {
        if playback_enabled() {
            backend::preload(&self.shared);
        } else if self.shared.kind == Kind::Video {
            lock(&self.shared.ctl).preloaded = true;
            #[cfg(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"), test))]
            super::web::queue_pre_enable_video(&self.shared);
        }
    }

    /// Start or resume playback. After [`PlayerState::Ended`] it starts from the beginning.
    pub fn play(&self) {
        self.send(Event::Play);
    }
    pub fn pause(&self) {
        self.send(Event::Pause);
    }
    /// Jump to `seconds` (clamped to the clip). Keeps playing if it was playing.
    pub fn seek(&self, seconds: f64) {
        if lock(&self.shared.ctl).live_stream {
            return;
        }
        self.send(Event::Seek { to: seconds, exact: true });
    }
    /// Jump to the nearest keyframe at or before `seconds` (clamped to the clip), skipping the
    /// decode of intermediate frames up to the target. Use while dragging a scrub bar, then call
    /// [`seek`](Self::seek) on release for the exact frame.
    ///
    /// On Windows (Media Foundation) this keeps the first keyframe returned by the source reader
    /// and reports that keyframe's timestamp through [`time`](Self::time) once it lands; on macOS
    /// (`AVPlayer`) it seeks with infinite tolerances (`kCMTimePositiveInfinity`). Headless runs
    /// treat it as [`seek`](Self::seek); on platforms without playback support, clips remain in
    /// [`PlayerState::Failed`] with [`is_seeking`](Self::is_seeking) returning `false`. Keeps
    /// playing if it was playing.
    ///
    /// ```no_run
    /// let clip = rune_media_av::Player::file("capture.mp4");
    /// clip.seek_fast(12.5);
    /// clip.seek(12.5);
    /// ```
    pub fn seek_fast(&self, seconds: f64) {
        if lock(&self.shared.ctl).live_stream {
            return;
        }
        self.send(Event::Seek { to: seconds, exact: false });
    }
    /// Pause playback and step by `frames` video pictures (positive moves forward, negative moves
    /// backward), clamped to the clip's first and last frames.
    ///
    /// Stepping by `0` pauses without seeking. Stepping past either end keeps the current boundary
    /// frame without starting a seek. No-op for [`Player::audio`], failed clips, and platforms
    /// without playback support (where clips start in [`PlayerState::Failed`]).
    ///
    /// While the target picture is being decoded, [`is_seeking`](Self::is_seeking) returns `true`
    /// and [`presented_time`](Self::presented_time) continues to report the picture still on screen
    /// until the new one lands. On macOS, a ready `AVPlayer` uses `AVPlayerItem.step(byCount:)`
    /// when the item supports it and falls back to an exact seek otherwise; Windows and headless
    /// runs perform an exact seek to the neighbouring frame.
    ///
    /// ```no_run
    /// let clip = rune_media_av::Player::file("capture.mp4");
    /// clip.step(1);
    /// clip.step(-1);
    /// ```
    pub fn step(&self, frames: i32) {
        if self.shared.kind == Kind::Audio || lock(&self.shared.ctl).live_stream {
            return;
        }
        self.send(Event::Step(frames));
    }
    /// Playback speed while playing; 1 is normal. Negative and non-finite rates are ignored.
    pub fn set_rate(&self, rate: f32) {
        if rate.is_finite() && rate > 0.0 {
            self.send(Event::Rate(rate.clamp(0.01, 64.0)));
        }
    }
    pub fn set_looping(&self, looping: bool) {
        if lock(&self.shared.ctl).live_stream {
            return;
        }
        self.edit(|c| c.looping = looping);
    }
    /// Sound plays only while unmuted. Videos start muted, audio clips unmuted.
    /// No-op for video-only players ([`Player::video_only`]), which stay muted.
    pub fn set_muted(&self, muted: bool) {
        if self.shared.video_only {
            return;
        }
        self.edit(|c| c.muted = muted);
    }
    /// The sound's gain while unmuted, from 0 (silent) to 1 (as recorded, the default).
    /// Non-finite values are ignored.
    pub fn set_volume(&self, volume: f32) {
        if volume.is_finite() {
            self.edit(|c| c.volume = volume.clamp(0.0, 1.0));
        }
    }
    /// Routes sound to the platform audio output device UID (from
    /// [`list_audio_output_devices`](crate::list_audio_output_devices)). Applied on macOS
    /// (`AVPlayer.audioOutputDeviceUniqueID`), Windows (WASAPI render endpoint ID), and web
    /// browsers supporting `HTMLMediaElement.setSinkId`. `None` (default) or an empty string
    /// follows the system output; other platforms record the UID without changing routing (check
    /// [`supports_output_device`](Self::supports_output_device)).
    /// ```no_run
    /// let clip = rune_media_av::Player::audio("track.m4a");
    /// clip.set_output_device(Some("BuiltInSpeakerDevice"));
    /// ```
    pub fn set_output_device(&self, uid: Option<&str>) {
        let uid = uid.filter(|s| !s.is_empty());
        if lock(&self.shared.ctl).output_device.as_deref() == uid {
            return;
        }
        self.edit(|c| c.set_output_device(uid));
    }
    /// Called, from any thread, when the state changes: loaded, ended, failed, or started
    /// again by a loop. Hand it the app's `setup` waker so `poll` sees an audio clip end
    /// without ticking. Nothing calls it for progress. If the state already changed (loaded, or
    /// failed at once on an unsupported format), it's called once right away.
    pub fn set_waker(&self, waker: rune_core::Waker) {
        self.shared.waker.set(waker);
        self.shared.settle(false);
    }

    pub fn state(&self) -> PlayerState {
        self.read().state()
    }
    /// Whether `play` is in effect (also true while loading after `play`).
    pub fn is_playing(&self) -> bool {
        lock(&self.shared.ctl).playing()
    }
    /// Whether the browser rejected the most recent [`play`](Self::play) attempt due to autoplay
    /// policy (`NotAllowedError`).
    ///
    /// On web, playback pauses (keeping the media element alive) without retrying automatically
    /// so a later [`play`](Self::play) inside a user gesture can retry without recreating the
    /// player: when metadata is loaded the state is [`PlayerState::Ready`]; when rejected before
    /// metadata arrives the state remains [`PlayerState::Loading`] with `autoplay_blocked() == true`
    /// and transitions to [`PlayerState::Ready`] (still paused and blocked) once metadata lands.
    /// Cleared on [`play`](Self::play), [`pause`](Self::pause), [`seek`](Self::seek),
    /// [`seek_fast`](Self::seek_fast), or failure. Always `false` off web.
    pub fn autoplay_blocked(&self) -> bool {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
        {
            lock(&self.shared.ctl).autoplay_blocked
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio")))]
        {
            false
        }
    }
    /// Whether a [`seek`](Self::seek), [`seek_fast`](Self::seek_fast) or [`step`](Self::step) is
    /// still waiting for its picture (or position, for audio) to land.
    ///
    /// Returns `false` once the target picture has been shown, if the clip has failed, and in
    /// headless runs or on unsupported backends.
    ///
    /// ```no_run
    /// let clip = rune_media_av::Player::file("capture.mp4");
    /// clip.seek_fast(12.5);
    /// if !clip.is_seeking() {
    ///     clip.seek_fast(13.0);
    /// }
    /// ```
    pub fn is_seeking(&self) -> bool {
        backend::is_seeking(&self.shared)
    }
    /// Playback position in seconds. Video: as of the last drawn frame (or the last `seek`).
    /// Audio: read from the player when called on the main thread while it plays.
    pub fn time(&self) -> f64 {
        let (time, live) = {
            let c = self.read();
            (c.time, c.live())
        };
        backend::live_time(&self.shared, live).unwrap_or(time)
    }
    /// Media presentation timestamp (in seconds) of the video picture currently shown on
    /// [`surface`](Self::surface) (or the platform video layer).
    ///
    /// Distinct from [`time`](Self::time): while a seek or [`step`](Self::step) is in flight,
    /// `presented_time` continues to report the previous picture's timestamp, and once paused on
    /// a landed frame it reports that frame's own timestamp rather than the requested seek target.
    /// Returns `None` before any picture has landed, for [`Player::audio`], on failed clips, and
    /// on unsupported backends.
    ///
    /// ```no_run
    /// let clip = rune_media_av::Player::file("capture.mp4");
    /// if let (Some(pts), Some(fd)) = (clip.presented_time(), clip.frame_duration()) {
    ///     let _frame = (pts / fd).round() as u64;
    /// }
    /// ```
    pub fn presented_time(&self) -> Option<f64> {
        backend::presented_time(&self.shared)
    }
    /// Length in seconds, once loaded.
    pub fn duration(&self) -> Option<f64> {
        self.read().duration
    }
    /// Nominal duration of one video frame in seconds, once loaded.
    ///
    /// Returns `None` before the clip loads, for [`Player::audio`], on unsupported backends, or
    /// when the video stream reports no valid positive frame rate.
    ///
    /// ```no_run
    /// let clip = rune_media_av::Player::file("capture.mp4");
    /// if let Some(fd) = clip.frame_duration() {
    ///     let _fps = 1.0 / fd;
    /// }
    /// ```
    pub fn frame_duration(&self) -> Option<f64> {
        if self.shared.kind == Kind::Audio {
            return None;
        }
        lock(&self.shared.ctl).meta.and_then(|m| m.frame).filter(|f| f.is_finite() && *f > 0.0)
    }
    /// Whether the clip has a sound track it can play (a page's media controls grey the mute
    /// button for one without); returns `Some(false)` for [`Player::video_only`], and `None`
    /// until the clip's facts are read otherwise.
    pub fn has_sound(&self) -> Option<bool> {
        if self.shared.video_only {
            return Some(false);
        }
        lock(&self.shared.ctl).meta.map(|m| m.sound)
    }
    pub fn natural_size(&self) -> Option<(u32, u32)> {
        lock(&self.shared.ctl).size
    }
    pub fn rate(&self) -> f32 {
        lock(&self.shared.ctl).rate
    }
    pub fn looping(&self) -> bool {
        lock(&self.shared.ctl).looping
    }
    pub fn muted(&self) -> bool {
        lock(&self.shared.ctl).muted
    }
    pub fn volume(&self) -> f32 {
        lock(&self.shared.ctl).volume
    }
    /// The audio output device UID last set, or `None` when following the system output.
    /// ```no_run
    /// let clip = rune_media_av::Player::audio("track.m4a");
    /// assert_eq!(clip.output_device(), None);
    /// ```
    pub fn output_device(&self) -> Option<String> {
        lock(&self.shared.ctl).output_device.clone()
    }
    /// Whether this target and active backend apply [`set_output_device`](Self::set_output_device)
    /// to playback (macOS with `macos-media`, Windows with `windows-media`, and web browsers that
    /// expose `HTMLMediaElement.prototype.setSinkId` with `web-audio`).
    /// ```
    /// let _supported = rune_media_av::Player::supports_output_device();
    /// ```
    pub fn supports_output_device() -> bool {
        #[cfg(any(
            all(target_os = "macos", feature = "macos-media"),
            all(target_os = "windows", feature = "windows-media")
        ))]
        {
            true
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
        {
            super::web::supports_sink_id()
        }
        #[cfg(not(any(
            all(target_os = "macos", feature = "macos-media"),
            all(target_os = "windows", feature = "windows-media"),
            all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio")
        )))]
        {
            false
        }
    }
    /// The surface video frames land in: for frame observers and draw counts.
    pub fn surface(&self) -> &NativeSurface {
        &self.surface
    }
}

impl rune_core::hosted_surface::AsHostedVideo for Player {
    #[inline]
    fn to_hosted_video_surface(&self) -> rune_core::hosted_surface::HostedSurface {
        rune_core::hosted_surface::AsHostedSurface::to_hosted_surface(self.surface())
    }
}

impl Player {

    /// On web (`wasm32`, with `web-audio` or `web-video`), returns the detached browser
    /// `HTMLVideoElement` (or `HTMLAudioElement` for [`Player::audio`]) backing this clip,
    /// creating it lazily when playback is active and the source is valid.
    ///
    /// Typed as [`wasm_bindgen::JsValue`] (matching `WebFile::js_file` and `FileHandle::js_file`)
    /// so Rune's public API does not pin callers to a specific `web-sys` version; callers can
    /// immediately invoke browser APIs such as `requestPictureInPicture()`.
    ///
    /// Returns `None` in headless runs (before a windowed web event loop starts), on failed
    /// clips, or if the browser document is unavailable.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-audio"))]
    pub fn js_element(&self) -> Option<wasm_bindgen::JsValue> {
        backend::js_element(&self.shared)
    }

    /// Registers a WebVTT subtitle track by `url`, BCP 47 `language` tag (for example `"en"`),
    /// and optional display `label`, returning its stable track ID.
    ///
    /// On web (`wasm32`, with `web-video`), tracks attach as `<track kind="subtitles">` children
    /// of the underlying media element (immediately if it exists, or once it is created) with the
    /// selected track in `"hidden"` mode (switching to `"showing"` during Picture-in-Picture if
    /// opted in via [`set_pip_native_captions`](Self::set_pip_native_captions)) so the browser
    /// fetches and parses cues while the app draws them in Rune via
    /// [`active_text_cues`](Self::active_text_cues) or
    /// [`active_text_cue`](Self::active_text_cue). When the track list is empty, the newly added
    /// track is selected automatically; adding more tracks keeps the current selection (including
    /// an explicit [`select_text_track(None)`](Self::select_text_track) disable).
    ///
    /// Returns `None` for empty or `file://` URLs, failed clips, or platforms without WebVTT
    /// text-track support.
    ///
    /// ```no_run
    /// let clip = rune_media_av::Player::url("https://example.com/movie.mp4");
    /// if let Some(en) = clip.add_text_track("https://example.com/en.vtt", "en", Some("English")) {
    ///     clip.replace_text_track(en, "https://example.com/fr.vtt", "fr", Some("French"));
    /// }
    /// ```
    pub fn add_text_track(&self, url: &str, language: &str, label: Option<&str>) -> Option<u64> {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
        {
            backend::add_text_track(&self.shared, url, language, label)
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")))]
        {
            let _ = (url, language, label);
            None
        }
    }

    /// Replaces the WebVTT track identified by `id` in place with a new `url`, `language`, and
    /// optional `label`, keeping `id` and whether the track is currently active.
    ///
    /// Calling this with the same normalized `(url, language, label)` is a no-op and returns
    /// `true` without reloading the track. If the replaced track was active and changed, stale
    /// cues clear immediately until the new WebVTT resource emits cues.
    ///
    /// Returns `false` if `id` is unknown, `url` is invalid, the clip has failed, or the platform
    /// does not support WebVTT text tracks.
    pub fn replace_text_track(&self, id: u64, url: &str, language: &str, label: Option<&str>) -> bool {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
        {
            backend::replace_text_track(&self.shared, id, url, language, label)
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")))]
        {
            let _ = (id, url, language, label);
            false
        }
    }

    /// Removes the WebVTT track identified by `id`. If it was active, clears the active track and
    /// any active cues and wakes windows drawing this clip.
    ///
    /// Returns `false` if `id` is unknown or unsupported on this platform.
    pub fn remove_text_track(&self, id: u64) -> bool {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
        {
            backend::remove_text_track(&self.shared, id)
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")))]
        {
            let _ = id;
            false
        }
    }

    /// Removes all registered WebVTT text tracks, clearing the active selection and cues.
    /// No-op on platforms without WebVTT text-track support.
    pub fn clear_text_tracks(&self) {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
        backend::clear_text_tracks(&self.shared);
    }

    /// Selects the active WebVTT track by `id` (`Some(id)`), or disables all tracks (`None`).
    ///
    /// Returns `true` on web when `id` is `None` or matches a registered track; `false` when `id`
    /// is unknown or on platforms without WebVTT text-track support.
    pub fn select_text_track(&self, id: Option<u64>) -> bool {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
        {
            backend::select_text_track(&self.shared, id)
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")))]
        {
            let _ = id;
            false
        }
    }

    /// Returns the ID of the currently selected WebVTT text track, or `None` when disabled or
    /// unsupported.
    pub fn active_text_track(&self) -> Option<u64> {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
        {
            backend::active_text_track(&self.shared)
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")))]
        {
            None
        }
    }

    /// Returns the non-empty cue texts currently active on the selected WebVTT track, in DOM
    /// order, for rendering subtitles inside Rune over the video surface.
    ///
    /// Views drawing this player automatically wake and re-run when browser `cuechange` updates
    /// the active cue list. Returns an empty `Vec` when no track is active, between cues, or on
    /// platforms without WebVTT text-track support.
    pub fn active_text_cues(&self) -> Vec<String> {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
        {
            backend::active_text_cues(&self.shared)
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")))]
        {
            Vec::new()
        }
    }

    /// Convenience wrapper over [`active_text_cues`](Self::active_text_cues) that joins all
    /// simultaneous active cues with `"\n"`, returning `None` when no cue is active.
    pub fn active_text_cue(&self) -> Option<String> {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
        {
            backend::active_text_cue(&self.shared)
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")))]
        {
            None
        }
    }

    /// Whether this video clip can enter Picture-in-Picture on the current platform.
    ///
    /// - **macOS:** `true` when `AVPictureInPictureController.isPictureInPictureSupported` is
    ///   enabled, the clip is a non-failed video in a windowed run, and its lazily attached
    ///   controller currently reports `isPictureInPicturePossible`. Stays `true` while active if
    ///   the controller remains possible so toggle controls can stay visible.
    /// - **Web (`wasm32`, `web-video`):** `true` when `document.pictureInPictureEnabled` is
    ///   `true`, `video.disablePictureInPicture` is not set, and `requestPictureInPicture` is
    ///   exposed.
    /// - Always `false` on unsupported platforms (Windows, Linux, web without `web-video`), for
    ///   [`Player::audio`], in headless runs, and on failed clips.
    pub fn can_enter_picture_in_picture(&self) -> bool {
        #[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")))]
        {
            backend::can_enter_picture_in_picture(&self.shared)
        }
        #[cfg(not(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))))]
        {
            false
        }
    }

    /// Requests Picture-in-Picture for this video clip on macOS (`AVKit`) and web (`wasm32`,
    /// `web-video`).
    ///
    /// - **macOS:** attaches an `AVPictureInPictureController` to the clip's existing `AVPlayer`
    ///   session so playback, audio, and position carry over continuously while the floating
    ///   system window is open (even when the inline view stops drawing). If the controller is
    ///   still preparing, the request starts automatically once `isPictureInPicturePossible` turns
    ///   `true`. Playback is pinned against parked-player eviction and inline stall recreation
    ///   while Picture-in-Picture is starting or active.
    /// - **Web (`wasm32`, `web-video`):** dispatches `HTMLVideoElement.requestPictureInPicture()`
    ///   synchronously so calling it from a click or key handler preserves transient user
    ///   activation, lazily creating the detached `<video>` element when needed.
    ///
    /// Missing APIs, disabled Picture-in-Picture, audio clips, headless runs, failed clips, and
    /// rejected promises are ignored without panicking. No-op on unsupported platforms.
    pub fn request_picture_in_picture(&self) {
        #[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")))]
        backend::request_picture_in_picture(&self.shared);
    }

    /// Exits Picture-in-Picture if this video clip is currently active (or cancels a pending start
    /// request on macOS). Supported on macOS (`AVKit`) and web (`wasm32`, `web-video`).
    ///
    /// Missing APIs and rejected promises are ignored cleanly. No-op on unsupported platforms or
    /// for [`Player::audio`].
    pub fn exit_picture_in_picture(&self) {
        #[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")))]
        backend::exit_picture_in_picture(&self.shared);
    }

    /// Whether this video clip is currently in Picture-in-Picture mode on macOS (`AVKit`) or web
    /// (`wasm32`, `web-video`).
    ///
    /// Updated from `AVPictureInPictureControllerDelegate` callbacks on macOS and
    /// `enterpictureinpicture` / `leavepictureinpicture` events on web (never optimistically),
    /// waking views when state changes. Always `false` on unsupported platforms, in headless runs,
    /// or for [`Player::audio`].
    pub fn is_picture_in_picture(&self) -> bool {
        #[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")))]
        {
            backend::is_picture_in_picture(&self.shared)
        }
        #[cfg(not(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"), all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))))]
        {
            false
        }
    }

    /// Controls whether the active WebVTT text track switches from `"hidden"` to `"showing"`
    /// while this video clip is in browser Picture-in-Picture on web (`wasm32`, `web-video`).
    ///
    /// Defaults to `false`, keeping active tracks in `"hidden"` mode so apps draw cues on top of
    /// the canvas via [`active_text_cues`](Self::active_text_cues) /
    /// [`active_text_cue`](Self::active_text_cue) without double-rendering. Set `true` to let
    /// the browser render native captions inside the Picture-in-Picture window (which mirrors the
    /// `<video>` element directly); the active track returns to `"hidden"` on
    /// `leavepictureinpicture`, while `activeCues` and `cuechange` keep updating in both modes.
    /// Inactive tracks stay `"disabled"`.
    ///
    /// Calling this while already in Picture-in-Picture updates the active track's mode
    /// immediately. No-op on non-web platforms or for [`Player::audio`].
    pub fn set_pip_native_captions(&self, show: bool) {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
        backend::set_pip_native_captions(&self.shared, show);
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")))]
        let _ = show;
    }

    /// Whether browser-native captions are enabled for the active WebVTT track while this video
    /// clip is in Picture-in-Picture mode.
    ///
    /// Defaults to `false`. Always `false` on non-web platforms or for [`Player::audio`].
    pub fn pip_native_captions(&self) -> bool {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
        {
            backend::pip_native_captions(&self.shared)
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")))]
        {
            false
        }
    }

    fn read(&self) -> MutexGuard<'_, Control> {
        if self.shared.kind == Kind::Audio && !playback_enabled() {
            self.shared.open_now();
            self.shared.follow_clock();
        }
        lock(&self.shared.ctl)
    }

    /// A handle edit that changes the clip's phase. Handle edits ask for no effects.
    fn send(&self, event: Event) {
        self.edit(|c| {
            step(c, event);
        });
    }

    fn edit(&self, f: impl FnOnce(&mut Control)) {
        // Headless audio: fold in the time played up to now at the old rate, then restart the
        // clock from the edit.
        let clock = (self.shared.kind == Kind::Audio && !playback_enabled()).then(headless_clock).flatten();
        if clock.is_some() {
            self.shared.open_now();
        }
        {
            let mut c = lock(&self.shared.ctl);
            if let Some(now) = clock {
                c.advance_virtual(now);
            }
            f(&mut c);
            if let Some(now) = clock {
                c.advance_virtual(now);
            }
        }
        if clock.is_some() {
            self.shared.settle(false);
        }
        backend::apply(&self.shared);
        self.shared.wake_windows();
    }
}
