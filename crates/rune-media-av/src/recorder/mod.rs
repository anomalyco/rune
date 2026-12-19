//! Audio recording: a cheap, cloneable [`Recorder`] handle that records the microphone to a
//! file (or a browser `Blob` object URL on web), with elapsed time and a smoothed input level to
//! draw.
//!
//! Platform backends:
//! - **macOS** (`macos-media`): `AVAudioRecorder` on its own thread (AAC or WAV, metering built
//!   in), publishing levels 30 times a second.
//! - **Windows**: WASAPI capture (`IAudioClient` / `IAudioCaptureClient`) writing 16-bit PCM
//!   WAV, M4A/AAC via Media Foundation `IMFSinkWriter`, or Opus/WebM via runtime `opus.dll`.
//! - **Linux**: runtime-`dlopen` PipeWire/PulseAudio (`libpulse-simple.so.0`) with ALSA fallback,
//!   writing 16-bit PCM WAV or Opus/WebM via runtime-`dlopen` `libopus.so.0`.
//! - **Web** (`wasm32-unknown-unknown`, `web-video`): browser `getUserMedia` + `MediaRecorder`
//!   (`audio/webm;codecs=opus` -> `audio/webm` -> `audio/mp4` fallback) with `AnalyserNode`
//!   metering, returning a `blob:` URL in [`Recording::path`].
//!
//! Native headless runs (no window event loop yet, as with `Player`) default to
//! [`FakeMicrophone`] instead of opening a device unless [`RecorderConfig::require_device`] (or
//! [`Recorder::require_device`]) is `true`: elapsed time follows the virtual clock of the runtime
//! stepping on the thread that started them, levels come from the fake samples in 10 ms blocks (so
//! they don't depend on the frame rate), and `stop` writes a WAV file (or returns WAV bytes for
//! [`Recorder::to_memory`]). On web (`wasm32`), recorders always use the browser backend unless an
//! explicit [`Recorder::fake`] is set.

mod container;
mod control;
mod error;
mod fake;
mod format;
mod meter;
#[cfg(any(
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "windows", feature = "windows-media"),
    target_os = "linux",
    test
))]
mod pcm;
mod shared;

#[cfg(all(target_os = "macos", feature = "macos-media"))]
mod macos;
#[cfg(all(target_os = "macos", feature = "macos-media"))]
use macos as backend;

#[cfg(all(target_os = "windows", feature = "windows-media"))]
mod windows;
#[cfg(all(target_os = "windows", feature = "windows-media"))]
use self::windows as backend;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use self::linux as backend;

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"), test))]
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")), allow(dead_code))]
mod web;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"))]
use self::web as backend;

#[cfg(not(any(
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "windows", feature = "windows-media"),
    target_os = "linux",
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")
)))]
mod unsupported;
#[cfg(not(any(
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "windows", feature = "windows-media"),
    target_os = "linux",
    all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")
)))]
use unsupported as backend;

pub use error::RecorderError;
pub use fake::FakeMicrophone;
pub use format::{
    DEFAULT_RECORD_CHANNELS, DEFAULT_RECORD_SAMPLE_RATE, MAX_RECORD_CHANNELS,
    MAX_RECORD_SAMPLE_RATE, MIN_RECORD_SAMPLE_RATE, RecordFormat, RecorderConfig,
};
pub use meter::Level;
pub(crate) use meter::Meter;

use crate::lock::lock;
use crate::video::WakerSlot;
use control::{Control, Event};
use rune_core::live::Live;
use rune_core::time::Instant;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

/// Where a recorder is.
///
/// The `Interrupted` and `Failed` messages start lower case and have no final period, so they
/// read after a colon ("Couldn't record: {message}"). Capitalize the first letter to show one
/// on its own. Later versions keep this form.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RecorderState {
    /// Not started, or cancelled.
    Idle,
    /// Asking for permission or opening the input.
    Starting,
    Recording,
    Paused,
    /// Stopped with the file written.
    Stopped,
    /// The input went away mid-recording (unplugged, or the default input changed). What was
    /// captured is saved; `stop` returns it and `cancel` deletes it.
    Interrupted(String),
    /// Couldn't record: no permission, no input, an unwritable path, or an unsupported
    /// platform. `start` tries again.
    Failed(String),
}

/// Capture device access (microphone or camera), as the system reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MediaPermission {
    /// Access is granted.
    Granted,
    /// The user said no; only system settings can change it.
    Denied,
    /// Not asked yet: [`Recorder::request_permission`], [`Recorder::start`], or
    /// [`Camera::request_permission`](crate::Camera::request_permission) asks.
    Undetermined,
    /// The system won't allow capture (device management, parental controls), or this
    /// platform cannot query or capture media.
    Restricted,
}

/// Compatibility alias for [`MediaPermission`], kept for existing microphone callers.
pub use MediaPermission as MicPermission;

/// A finished recording.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Recording {
    /// The file, ready for [`Player::audio`](crate::Player::audio). Its extension follows
    /// the format, and a [fake microphone](Recorder::fake) always writes `.wav`, so read the
    /// type from this path rather than from the one given to [`Recorder::to_file`].
    ///
    /// Empty (`PathBuf::new()`) for recordings created with [`Recorder::to_memory`] or
    /// [`Recorder::to_memory_with_config`]; read [`bytes`](Self::bytes) instead.
    pub path: PathBuf,
    /// Seconds of audio, pauses excluded.
    pub duration: f64,
    /// Encoded container bytes when created with [`Recorder::to_memory`] or
    /// [`Recorder::to_memory_with_config`]; `None` for file-backed recordings.
    pub bytes: Option<Vec<u8>>,
}

/// Records the microphone to a file. Clones share one recorder; dropping the last clone while
/// recording stops it and keeps the file.
///
/// ```no_run
/// # mod rune {
/// #     pub use rune_media_av::{Player, Recorder};
/// #     pub struct El;
/// #     impl El {
/// #         pub fn w(self, _: f32) -> Self { self }
/// #         pub fn h(self, _: f32) -> Self { self }
/// #         pub fn live_scale(self, _: &rune_core::Live<f32>) -> Self { self }
/// #     }
/// #     pub fn el() -> El { El }
/// # }
/// let rec = rune::Recorder::to_file("note.m4a"); // AAC; "note.wav" records WAV
/// rec.start();
/// // In a view, a level bar that redraws without re-running the view:
/// let bar = rune::el().w(4.0).h(40.0).live_scale(&rec.live_level());
/// // or read `rec.level().meter()` and `rec.elapsed()` from `poll`.
/// let note = rec.stop()?;
/// let clip = rune::Player::audio(note.path);
/// # Ok::<(), String>(())
/// ```
///
/// macOS asks for microphone access the first time an app records, and ends an app whose
/// Info.plist has no `NSMicrophoneUsageDescription`. Rune checks first: a bundled app without
/// the key fails to start with a clear message instead. An unbundled binary run from a
/// terminal is attributed to the terminal, which asks on its behalf. Hardened-runtime apps
/// also need the `com.apple.security.device.audio-input` entitlement (sandboxed apps
/// `com.apple.security.device.microphone`); an ad-hoc signed dev build may be denied without
/// a prompt.
#[derive(Clone)]
pub struct Recorder {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Recorder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let c = lock(&self.shared.ctl);
        f.debug_struct("Recorder").field("path", &self.shared.path).field("state", &c.status()).field("elapsed", &c.elapsed).finish_non_exhaustive()
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Options {
    pub format: RecordFormat,
    pub sample_rate: u32,
    pub channels: u16,
    pub device_id: Option<String>,
    pub require_device: bool,
    pub private_file: bool,
    pub max_duration: Option<Duration>,
    fake: Option<FakeMicrophone>,
}

impl Options {
    fn from_config(config: RecorderConfig) -> Self {
        Self {
            format: config.format,
            sample_rate: config.sample_rate,
            channels: config.channels,
            device_id: config.device_id,
            require_device: config.require_device,
            private_file: config.private_file,
            max_duration: config.max_duration,
            fake: None,
        }
    }
}

pub(crate) struct Shared {
    path: Option<PathBuf>,
    opts: Mutex<Options>,
    ctl: Mutex<Control>,
    /// In-flight asynchronous stop session and completion callbacks (used on web).
    pending_stop: Mutex<Option<shared::PendingStop>>,
    /// The published level: peak and RMS f32 bits in one word, so reads take no lock and
    /// always see a matching pair.
    level: AtomicU64,
    /// The published unsmoothed level of the most recent block, packed identically to `level`.
    raw_level: AtomicU64,
    /// Whether a fake recording is in progress, so `level` and `raw_level` know to catch it up
    /// without locking for a device recording.
    faked: AtomicBool,
    live: Live<f32>,
    live_raw: Live<f32>,
    waker: WakerSlot,
}

/// Whether recorders use the device backend: in a window, and always in a browser (which has
/// no headless mode and no file system for a fake microphone's WAV).
fn devices() -> bool {
    cfg!(all(target_arch = "wasm32", target_os = "unknown")) || crate::video::playback_enabled()
}

/// Seconds since the first recorder looked, for elapsed time in a window.
fn wall_now() -> f64 {
    static ORIGIN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    ORIGIN.get_or_init(rune_core::time::now).elapsed().as_secs_f64()
}

rune_core::tls::thread_local! {
    /// Fake recorders following this thread's headless clock.
    static HEADLESS: std::cell::RefCell<Vec<Weak<Shared>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// `follow_headless` and `reset_headless`: a frame to catch up to, and a runtime starting over.
type HeadlessHooks = (fn(), fn());

/// Set by `Recorder::to_file`: every runtime's frame calls the hooks through this, so an app that
/// never makes a `Recorder` doesn't link a recorder's state machine.
static HEADLESS_HOOKS: std::sync::OnceLock<HeadlessHooks> = std::sync::OnceLock::new();

/// A headless runtime starts a frame: fake recorders started on this thread catch up to it,
/// so bound level meters move and an unplugged fake microphone interrupts on time.
#[doc(hidden)]
pub fn headless_frame(_clock: f64) {
    if let Some((follow, _)) = HEADLESS_HOOKS.get() { follow(); }
}

/// A new runtime on this thread starts its clock at 0: fake recordings keep their elapsed
/// time and go on from there.
#[doc(hidden)]
pub fn headless_reset() {
    if let Some((_, reset)) = HEADLESS_HOOKS.get() { reset(); }
}

fn follow_headless() {
    let recorders: Vec<Arc<Shared>> = HEADLESS.with_borrow_mut(|h| {
        h.retain(|w| w.strong_count() > 0);
        h.iter().filter_map(Weak::upgrade).collect()
    });
    for r in recorders {
        r.follow();
    }
}

fn reset_headless() {
    let recorders: Vec<Arc<Shared>> = HEADLESS.with_borrow(|h| h.iter().filter_map(Weak::upgrade).collect());
    for r in recorders {
        r.apply(Event::Tick);
        lock(&r.ctl).restart_clock();
    }
}

impl Recorder {
    /// How often a recording publishes its level in a window. A `poll` that draws elapsed
    /// time can ask for frames at this rate while recording with `tx.wake_after`.
    pub const METER_INTERVAL: Duration = Duration::from_millis(33);

    /// Whether live device recording has a platform backend on this target and feature set.
    /// Headless runs with [`FakeMicrophone`] work on every target regardless.
    pub const fn supported() -> bool {
        backend::IS_SUPPORTED
    }

    /// A recorder writing `path`: WAV when it ends in `.wav`, Opus/WebM when it ends in
    /// `.webm` or `.weba`, otherwise AAC, at 44.1 kHz mono. The format decides the file's
    /// extension: AAC writes `.m4a` (or keeps `.mp4`), WAV writes `.wav`, and Opus/WebM
    /// writes `.webm` (or keeps `.weba`), so `to_file("note")` writes `note.m4a`, and
    /// [`Recording::path`] is always the file (or browser `blob:` URL) written. Nothing happens
    /// until [`start`](Self::start); each start overwrites the file.
    #[inline]
    pub fn to_file(path: impl Into<PathBuf>) -> Self {
        Self::to_file_inner(path.into())
    }
    fn to_file_inner(path: PathBuf) -> Self {
        let format = RecordFormat::from_path(&path);
        Self::from_options(Some(path), Options::from_config(RecorderConfig::new(format)))
    }
    /// A recorder that captures encoded audio entirely in memory without creating or touching any
    /// file on disk. Defaults to 16-bit PCM WAV at 44.1 kHz mono. When stopped, encoded bytes are
    /// returned in [`Recording::bytes`] with an empty [`Recording::path`].
    ///
    /// Supports WAV on macOS, Windows, Linux, and [`FakeMicrophone`], and Opus/WebM on Windows
    /// and Linux. File-URL-only formats (such as AAC) and web `MediaRecorder` fail cleanly with
    /// [`RecorderError::Unsupported`].
    #[inline]
    pub fn to_memory() -> Self {
        Self::from_options(None, Options::from_config(RecorderConfig::new(RecordFormat::Wav)))
    }
    /// Creates a recorder writing `path` with a validated [`RecorderConfig`].
    pub fn with_config(path: impl Into<PathBuf>, config: RecorderConfig) -> Result<Self, String> {
        config.validate()?;
        Ok(Self::from_options(Some(path.into()), Options::from_config(config)))
    }
    /// Creates an in-memory recorder with a validated [`RecorderConfig`], without creating or
    /// touching any file on disk. Encoded bytes are returned in [`Recording::bytes`].
    pub fn to_memory_with_config(config: RecorderConfig) -> Result<Self, String> {
        config.validate()?;
        Ok(Self::from_options(None, Options::from_config(config)))
    }
    fn from_options(path: Option<PathBuf>, opts: Options) -> Self {
        HEADLESS_HOOKS.get_or_init(|| (follow_headless, reset_headless));
        Self {
            shared: Arc::new(Shared {
                opts: Mutex::new(opts),
                ctl: Mutex::new(Control::new(path.clone())),
                pending_stop: Mutex::new(None),
                path,
                level: AtomicU64::new(pack(Level::SILENT)),
                raw_level: AtomicU64::new(pack(Level::SILENT)),
                faked: AtomicBool::new(false),
                live: Live::new(0.0),
                live_raw: Live::new(0.0),
                waker: WakerSlot::default(),
            }),
        }
    }
    /// Returns the recorder's current [`RecorderConfig`].
    pub fn config(&self) -> RecorderConfig {
        let opts = lock(&self.shared.opts);
        RecorderConfig {
            format: opts.format,
            sample_rate: opts.sample_rate,
            channels: opts.channels,
            device_id: opts.device_id.clone(),
            require_device: opts.require_device,
            private_file: opts.private_file,
            max_duration: opts.max_duration,
        }
    }
    /// The format for the next start, overriding the extension's. The file's extension
    /// follows it: `to_file("note.m4a").format(RecordFormat::Wav)` writes `note.wav`.
    pub fn format(self, format: RecordFormat) -> Self {
        lock(&self.shared.opts).format = format;
        self
    }
    /// Device sample rate for the next start (default 44 100 Hz).
    pub fn sample_rate(self, hz: u32) -> Self {
        lock(&self.shared.opts).sample_rate = hz.clamp(MIN_RECORD_SAMPLE_RATE, MAX_RECORD_SAMPLE_RATE);
        self
    }
    /// Device channels for the next start: 1 (default) or 2.
    pub fn channels(self, channels: u16) -> Self {
        lock(&self.shared.opts).channels = channels.clamp(1, MAX_RECORD_CHANNELS);
        self
    }
    /// Selects the input device by [`AudioInputDevice::id`](crate::AudioInputDevice::id) for
    /// the next start. Passing an empty or whitespace-only string resets to the system default
    /// input device.
    pub fn device_id(self, id: impl Into<String>) -> Self {
        lock(&self.shared.opts).device_id = format::clean_device_id(id.into());
        self
    }
    /// The configured input device ID, or `None` when using the system default input.
    pub fn selected_device_id(&self) -> Option<String> {
        lock(&self.shared.opts).device_id.clone()
    }
    /// For the next start, when `require` is `true`, forbids the implicit headless
    /// [`FakeMicrophone`] fallback when no window loop is running and opens a real input device
    /// (failing with a typed [`RecorderError`] if unavailable). An explicit [`fake`](Self::fake)
    /// on this recorder still overrides this.
    pub fn require_device(self, require: bool) -> Self {
        lock(&self.shared.opts).require_device = require;
        self
    }
    /// For the next start, when `private` is `true`, stages output files in a unique
    /// `create_new` sibling file (`0o600` on Unix) and atomically renames into place on finalize
    /// so existing files are never truncated in place and symlinks are never followed. Fails with
    /// [`RecorderError::Unsupported`] for macOS [`RecordFormat::Aac`] (use [`RecordFormat::Wav`]).
    /// See [`RecorderConfig::private_file`] for platform details.
    pub fn private_file(self, private: bool) -> Self {
        lock(&self.shared.opts).private_file = private;
        self
    }
    /// For the next start, caps recording length (pauses excluded) to `duration`, auto-stopping
    /// cleanly into [`RecorderState::Stopped`] at the exact sample boundary on PCM-backed and
    /// [`FakeMicrophone`] paths. Fails with [`RecorderError::Unsupported`] for macOS
    /// [`RecordFormat::Aac`] and web (`wasm32`) `MediaRecorder`.
    pub fn max_duration(self, duration: Duration) -> Self {
        lock(&self.shared.opts).max_duration = Some(duration);
        self
    }
    /// Record from `mic` instead of a device, even in a window (where its level and elapsed
    /// time update when read). A fake microphone always writes 16-bit mono WAV at its input's
    /// rate: for an AAC recorder at `note.m4a` it writes `note.wav`, and [`Recording::path`]
    /// says so.
    pub fn fake(self, mic: FakeMicrophone) -> Self {
        lock(&self.shared.opts).fake = Some(mic);
        self
    }

    /// The file a device recording writes: the path given to [`to_file`](Self::to_file),
    /// with the format's extension. A fake microphone writes the `.wav` beside it.
    pub fn path(&self) -> PathBuf {
        match self.shared.path.as_deref() {
            Some(path) => lock(&self.shared.opts).format.with_extension(path),
            None => PathBuf::new(),
        }
    }

    /// Microphone access now. Headless: the installed [`FakeMicrophone`]'s (default
    /// `Granted`). Never asks.
    pub fn permission() -> MicPermission {
        if devices() { backend::permission() } else { FakeMicrophone::installed().permission }
    }
    /// Asks for microphone access if it's `Undetermined`, then calls `callback` with the
    /// answer, from any thread (at once when already decided, and always at once headless).
    /// macOS shows its prompt with the app's `NSMicrophoneUsageDescription`; a bundled app
    /// without one gets `Denied` rather than the crash macOS would cause.
    pub fn request_permission(callback: impl FnOnce(MicPermission) + Send + 'static) {
        if devices() { backend::request_permission(Box::new(callback)) } else { callback(FakeMicrophone::request_installed()) }
    }

    /// Starts recording, from `Idle`, `Stopped`, `Interrupted` or `Failed` (an interrupted
    /// recording's file is overwritten). Asks for permission first when it's `Undetermined`
    /// (the state is `Starting` meanwhile); without it the state becomes `Failed`.
    pub fn start(&self) {
        let shared = &self.shared;
        let fake = shared.fake_mic().is_some();
        let format = if fake { RecordFormat::Wav } else { lock(&shared.opts).format };
        let path = shared.path.as_deref().map(|p| format.with_extension(p));
        shared.apply(Event::Start { path, virtual_clock: fake && !devices() });
        shared.settle();
    }

    /// Pauses a recording; elapsed time and the file stop growing.
    pub fn pause(&self) {
        self.shared.apply(Event::Pause);
        self.shared.settle();
    }

    /// Resumes a paused recording into the same file.
    pub fn resume(&self) {
        self.shared.apply(Event::Resume);
        self.shared.settle();
    }

    /// Stops and finalizes the file (blocking for the few milliseconds that takes on native
    /// platforms), returning it. After an interruption, returns what was saved. Stopping while
    /// `Starting` abandons the start; stopping when not recording returns an error and changes
    /// nothing.
    ///
    /// On web (`wasm32`), browser `MediaRecorder` delivers its final audio chunk asynchronously
    /// before firing `onstop`, so this starts finalization and returns an error indicating async
    /// completion; use [`stop_async`](Self::stop_async) or read [`recording`](Self::recording)
    /// once [`state`](Self::state) reaches [`RecorderState::Stopped`].
    pub fn stop(&self) -> Result<Recording, String> {
        let result = self.shared.stop_sync();
        self.shared.settle();
        result
    }

    /// Stops recording and invokes `callback` with the finalized [`Recording`] (or error).
    ///
    /// On native platforms and headless [`FakeMicrophone`] runs, `callback` runs immediately
    /// before this method returns. On web (`wasm32`), `callback` runs inside `MediaRecorder`'s
    /// `onstop` handler after the final `dataavailable` chunk has been assembled into a `Blob`.
    pub fn stop_async(&self, callback: impl FnOnce(Result<Recording, String>) + Send + 'static) {
        self.shared.stop_async(Box::new(callback));
        self.shared.settle();
    }

    /// The most recently finalized [`Recording`], available once [`state`](Self::state) reaches
    /// [`RecorderState::Stopped`]. Cleared on the next [`start`](Self::start).
    pub fn recording(&self) -> Option<Recording> {
        lock(&self.shared.ctl).last_recording.clone()
    }

    /// Stops and deletes the file of a recording in progress (or interrupted), back to
    /// `Idle`. Only a file this recording created is deleted: a stopped recording's file is
    /// the app's and stays, and cancelling a start that hasn't opened the input yet leaves an
    /// earlier file at the same path alone.
    pub fn cancel(&self) {
        self.shared.apply(Event::Cancel);
        self.shared.settle();
    }

    pub fn state(&self) -> RecorderState {
        self.shared.lock_following().status()
    }
    /// The typed error for the current [`RecorderState::Failed`] or [`RecorderState::Interrupted`]
    /// state, or `None` otherwise. Cleared on the next [`start`](Self::start), or when an
    /// interrupted recording is cancelled or stopped.
    ///
    /// Returns an owned, cloned [`RecorderError`] (matching [`state`](Self::state) and
    /// [`recording`](Self::recording)) because the underlying recorder state is shared across
    /// clones and backend threads behind an internal `Mutex`, so a reference cannot borrow across
    /// the `MutexGuard` without exposing the lock.
    #[must_use]
    pub fn error(&self) -> Option<RecorderError> {
        self.shared.lock_following().error()
    }
    /// Whether audio is being captured now (`Recording`, not paused).
    pub fn is_recording(&self) -> bool {
        self.shared.lock_following().status() == RecorderState::Recording
    }
    /// Seconds recorded, pauses excluded: 0 until recording starts, held while paused and
    /// after stopping. Live from the clock in a window; the virtual clock headless.
    pub fn elapsed(&self) -> f64 {
        self.shared.lock_following().elapsed
    }
    /// The smoothed input level, silent unless recording. Takes no lock in a window and never
    /// allocates, so it's fine to read every frame.
    pub fn level(&self) -> Level {
        if self.shared.faked.load(Ordering::Relaxed) {
            self.shared.follow();
        }
        unpack(self.shared.level.load(Ordering::Acquire))
    }
    /// [`level().meter()`](Level::meter) as a [`Live`] value, for `live_scale`, `live_rect`
    /// or `live_opacity`: a bound meter redraws at the meter rate while recording without
    /// re-running the view, and draws nothing while idle or paused.
    pub fn live_level(&self) -> Live<f32> {
        self.shared.live.clone()
    }
    /// The unsmoothed input level of the most recent block in dBFS (`-160.0..=0.0`), silent unless
    /// recording. Unlike [`level`](Self::level), peak and RMS omit attack/release smoothing, so
    /// silence drops immediately to [`Level::SILENT`] with no release tail. Takes no lock in a
    /// window and never allocates, so it's fine to read every frame.
    ///
    /// On macOS `AVAudioRecorder` paths (where raw PCM is not exposed), this reflects the
    /// recorder's most recent platform-polled peak and average power before Rune's smoothing.
    pub fn raw_level(&self) -> Level {
        if self.shared.faked.load(Ordering::Relaxed) {
            self.shared.follow();
        }
        unpack(self.shared.raw_level.load(Ordering::Acquire))
    }
    /// [`raw_level().meter()`](Level::meter) as a [`Live`] value, mirroring the unsmoothed RMS in
    /// `0.0..=1.0` (`-60` dBFS and below is `0.0`, `0` dBFS is `1.0`) on the same meter ticks as
    /// [`live_level`](Self::live_level), without attack/release smoothing.
    pub fn live_raw_level(&self) -> Live<f32> {
        self.shared.live_raw.clone()
    }
    /// Called, from any thread, when the state changes: started, paused, resumed, stopped,
    /// interrupted or failed. Hand it the app's `setup` waker so `poll` hears a permission
    /// answer or an unplugged microphone. Nothing calls it for elapsed time or levels.
    pub fn set_waker(&self, waker: rune_core::Waker) {
        self.shared.waker.set(waker);
        self.shared.settle();
    }
}

fn pack(level: Level) -> u64 {
    (u64::from(level.peak_db().to_bits()) << 32) | u64::from(level.rms_db().to_bits())
}

fn unpack(bits: u64) -> Level {
    Level::new(f32::from_bits((bits >> 32) as u32), f32::from_bits(bits as u32))
}

#[cfg(test)]
mod controls_tests;
#[cfg(test)]
mod format_tests;
#[cfg(test)]
mod tests;
