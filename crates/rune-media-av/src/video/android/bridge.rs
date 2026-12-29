//! Cross-crate bridge between `rune-media-av`'s Android playback backend and `crates/rune`'s JNI
//! host (`dev.rune.RuneMediaPlayer`).
//!
//! Keeping the JNI implementation in `crates/rune` (backed by `rune_core::android_ffi`) keeps
//! `rune-media-av` free of JNI dependencies while letting Android apps play video and audio through
//! hardware `MediaCodec` + `MediaExtractor` + `AudioTrack`, pause cleanly on `Activity.onStop`,
//! and deterministically release codec instances on `Drop` or `Activity.onDestroy`.

use super::super::MediaStream;
#[cfg(target_os = "android")]
use super::super::Shared;
#[cfg(target_os = "android")]
use crate::lock::lock;
#[cfg(target_os = "android")]
pub use super::ahb::{
    AHB_FORCE_CPU_ENV, AHB_READER_MAX_IMAGES, AIMAGE_FORMAT_PRIVATE, format_crop_from_jni,
    log_video, resolve_ahb_crop,
};
#[cfg(target_os = "android")]
pub use super::live::AndroidLiveStreamReader;
pub use super::yuv::{
    check_plane_bounds, color_info_from_media_format, validate_frame_dimensions,
};
use crate::native_surface::ColorInfo;
#[cfg(target_os = "android")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "android")]
use std::sync::{Arc, Mutex, OnceLock, Weak};
#[cfg(not(target_os = "android"))]
use std::sync::Arc;

/// Decoded video frame payload delivered across the Android JNI boundary.
#[derive(Clone, Debug)]
pub enum AndroidFramePixels {
    /// Separate `YUV_420_888` plane byte arrays and strides from Android's `ImageReader`.
    Yuv420 {
        y: Vec<u8>,
        y_row_stride: usize,
        u: Vec<u8>,
        u_row_stride: usize,
        u_pixel_stride: usize,
        v: Vec<u8>,
        v_row_stride: usize,
        v_pixel_stride: usize,
    },
    /// Packed `RGBA_8888` pixel buffer with explicit row stride.
    Rgba8 {
        data: Vec<u8>,
        row_stride: usize,
    },
}

/// One decoded video frame transferred from Android `MediaCodec` to Rune.
#[derive(Clone, Debug)]
pub struct AndroidDecodedFrame {
    pub width: u32,
    pub height: u32,
    pub rotation_degrees: i32,
    pub pts_us: i64,
    pub color: ColorInfo,
    pub full_range: bool,
    pub pixels: AndroidFramePixels,
}

/// One GPU-backed `AHardwareBuffer` video frame acquired from Android's NDK `AImageReader`.
///
/// Color metadata, quantization range, optional HDR peak luminance, optional `sync_file` acquire
/// fence, and the `on_release` hook deleting the owning `AImage` are attached to `buffer`.
#[cfg(target_os = "android")]
#[derive(Debug)]
pub struct AndroidHardwareFrame {
    pub buffer: crate::native_surface::android::HardwareBuffer,
    pub crop: Option<crate::frame::CropRect>,
    pub rotation_degrees: i32,
    pub pts_us: i64,
}

/// Bit shift and 2-bit mask for the audio-focus state packed into
/// `RuneMediaPlayer.getStatusLongs()[0]`.
pub const STATUS_FOCUS_SHIFT: u32 = 5;
pub const STATUS_FOCUS_MASK: i64 = 0b11;
/// Bit flag in `RuneMediaPlayer.getStatusLongs()[0]` indicating active playback is starved waiting
/// for more source bytes.
pub const STATUS_FLAG_BUFFERING: i64 = 1 << 7;

/// External Android `AudioManager` focus state reported by `RuneMediaPlayer` and `RuneHlsEngine`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AndroidAudioFocusState {
    /// Normal app-controlled playback; no pending focus-driven pause or resume.
    #[default]
    Active,
    /// Native session paused due to permanent `AUDIOFOCUS_LOSS` (does not auto-resume).
    PausedPermanent,
    /// Native session paused due to `AUDIOFOCUS_LOSS_TRANSIENT` (auto-resumes on `AUDIOFOCUS_GAIN`
    /// unless the app explicitly pauses or plays first).
    PausedTransient,
    /// Native session resumed on `AUDIOFOCUS_GAIN` after `AUDIOFOCUS_LOSS_TRANSIENT`.
    Resumed,
}

impl AndroidAudioFocusState {
    /// Decodes the 2-bit audio-focus field from `RuneMediaPlayer.getStatusLongs()[0]`.
    #[inline]
    pub const fn from_status_flags(flags: i64) -> Self {
        match (flags >> STATUS_FOCUS_SHIFT) & STATUS_FOCUS_MASK {
            1 => Self::PausedPermanent,
            2 => Self::PausedTransient,
            3 => Self::Resumed,
            _ => Self::Active,
        }
    }
}

/// Snapshot of a live Android `RuneMediaPlayer` session's playback state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AndroidSessionStatus {
    pub ready: bool,
    pub ended: bool,
    pub seeking: bool,
    pub error: Option<String>,
    pub duration_us: i64,
    pub position_us: i64,
    pub width: u32,
    pub height: u32,
    pub rotation_degrees: i32,
    pub fps: f32,
    pub has_audio: bool,
    pub buffering: bool,
    pub audio_focus: AndroidAudioFocusState,
}

/// Raw audio-track descriptor reported by `dev.rune.RuneMediaPlayer` via `MediaExtractor`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AndroidAudioTrack {
    pub id: u64,
    pub mime: String,
    pub language: Option<String>,
    pub label: Option<String>,
    pub channels: Option<u32>,
    pub is_default: bool,
}

/// Active audio-track state reported by `dev.rune.RuneMediaPlayer`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AndroidActiveAudioTrack {
    #[default]
    None,
    /// A requested track switch is still queued or running on the decode worker thread.
    Pending,
    /// The settled `MediaExtractor` track index currently selected.
    Track(u64),
}

/// Resolved media source handed to the Android JNI player bridge.
#[derive(Clone, Debug)]
pub enum AndroidSourceSpec {
    FilePath(String),
    Uri(String),
    Stream(MediaStream),
}

/// Configuration passed when opening a live Android `MediaExtractor` + `MediaCodec` + `AudioTrack`
/// player session.
#[derive(Clone)]
pub struct AndroidOpenSpec {
    pub source: AndroidSourceSpec,
    pub headers: Vec<(String, String)>,
    pub audio_source: Option<AndroidSourceSpec>,
    pub audio_headers: Vec<(String, String)>,
    pub video_enabled: bool,
    pub prefer_hardware_buffer: bool,
    pub muted: bool,
    pub volume: f32,
    pub wake: Arc<dyn Fn() + Send + Sync>,
}

/// Handle to one live Android playback session.
///
/// Implementations must stop the background decode thread and release `MediaCodec`,
/// `MediaExtractor`, `AudioTrack`, and `ImageReader` deterministically in [`close`](Self::close)
/// and `Drop`.
pub trait AndroidPlayerSession: Send + Sync {
    fn status(&self) -> AndroidSessionStatus;
    fn set_rate(&self, rate: f32);
    fn set_volume(&self, volume: f32);
    fn set_muted(&self, muted: bool);
    fn seek_to(&self, position_us: i64, exact: bool);
    fn restart(&self, rate: f32);
    fn take_frame(&self) -> Option<AndroidDecodedFrame>;
    /// Pops the latest GPU-backed `AHardwareBuffer` frame (or a hard acquisition/validation error
    /// requesting dynamic downgrade to CPU `YUV_420_888`).
    #[cfg(target_os = "android")]
    fn take_hardware_frame(&self) -> Option<Result<AndroidHardwareFrame, String>> {
        None
    }
    fn audio_tracks(&self) -> (Vec<AndroidAudioTrack>, AndroidActiveAudioTrack) {
        (Vec::new(), AndroidActiveAudioTrack::None)
    }
    fn active_audio_track(&self) -> AndroidActiveAudioTrack {
        AndroidActiveAudioTrack::None
    }
    fn select_audio_track(&self, _id: u64) -> bool {
        false
    }
    fn pause_for_background(&self);
    fn close(&self);
}

/// Factory registered by `crates/rune`'s Android host during `nativeInit` / `JNI_OnLoad`.
pub trait AndroidPlayerFactory: Send + Sync {
    fn open(&self, spec: AndroidOpenSpec) -> Result<Box<dyn AndroidPlayerSession>, String>;
    fn probe_metadata(
        &self,
        spec: &AndroidSourceSpec,
        headers: &[(String, String)],
        video_enabled: bool,
    ) -> Result<AndroidSessionStatus, String>;
    fn decode_still(
        &self,
        spec: &AndroidSourceSpec,
        headers: &[(String, String)],
        at_us: i64,
    ) -> Result<AndroidDecodedFrame, String>;
}

#[cfg(target_os = "android")]
static FACTORY: OnceLock<Arc<dyn AndroidPlayerFactory>> = OnceLock::new();

#[cfg(target_os = "android")]
static ACTIVE_PLAYERS: Mutex<Vec<Weak<Shared>>> = Mutex::new(Vec::new());

#[cfg(target_os = "android")]
static CPU_RENDERER_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Records whether the Android host is currently presenting through the software `CpuSurface`
/// fallback so video players avoid (or downgrade from) Vulkan-only `AHardwareBuffer` delivery.
#[cfg(target_os = "android")]
pub fn set_android_cpu_renderer_active(active: bool) {
    CPU_RENDERER_ACTIVE.store(active, Ordering::Release);
}

#[cfg(target_os = "android")]
pub(super) fn is_cpu_renderer_active() -> bool {
    CPU_RENDERER_ACTIVE.load(Ordering::Acquire)
}

/// Installs the process-wide Android JNI media player factory (first install wins).
#[cfg(target_os = "android")]
pub fn install_android_player_factory(factory: Arc<dyn AndroidPlayerFactory>) {
    if FACTORY.set(factory).is_err() {
        // Already installed during an earlier view attachment; keep the live factory.
    }
}

#[cfg(target_os = "android")]
pub(super) fn factory() -> Result<&'static Arc<dyn AndroidPlayerFactory>, String> {
    FACTORY.get().ok_or_else(|| "Android media playback bridge is not initialized".to_owned())
}

#[cfg(target_os = "android")]
pub(super) fn register_player(shared: &Arc<Shared>) {
    let mut list = lock(&ACTIVE_PLAYERS);
    list.retain(|w| w.strong_count() > 0);
    if !list.iter().any(|w| std::ptr::eq(w.as_ptr(), Arc::as_ptr(shared))) {
        list.push(Arc::downgrade(shared));
    }
}

#[cfg(target_os = "android")]
fn live_players() -> Vec<Arc<Shared>> {
    let mut list = lock(&ACTIVE_PLAYERS);
    list.retain(|w| w.strong_count() > 0);
    list.iter().filter_map(Weak::upgrade).collect()
}

/// Pauses every active Android [`Player`](super::super::Player) when the hosting `Activity`
/// enters `onStop`, releasing audio focus and halting decode work in the background.
///
/// Audio players that opted into [`Player::set_background_playback`](super::super::Player::set_background_playback)
/// are left untouched so their playback state, rate, and audio focus continue under the app's
/// foreground service.
#[cfg(target_os = "android")]
pub fn pause_all_android_players() {
    for shared in live_players() {
        let paused = {
            let native = lock(&shared.native);
            let mut ctl = lock(&shared.ctl);
            if !super::state::should_pause_for_background(&ctl) {
                continue;
            }
            let live_position_us = native.session.as_ref().and_then(|session| {
                let pos = (ctl.live() && !ctl.is_seeking()).then(|| session.status()).and_then(
                    |status| (status.ready && !status.seeking).then_some(status.position_us),
                );
                session.pause_for_background();
                pos
            });
            super::state::apply_background_pause(&mut ctl, live_position_us)
        };
        if paused {
            shared.settle(true);
        }
    }
}

/// Deterministically closes and releases all active Android media sessions (invoked when the
/// hosting `Activity` is permanently destroyed).
#[cfg(target_os = "android")]
pub fn release_all_android_players() {
    for shared in live_players() {
        let (session, pool) = {
            let mut native = lock(&shared.native);
            (native.session.take(), native.plane_pool.take())
        };
        if let Some(session) = session {
            session.close();
        }
        if let Some(pool) = pool {
            pool.close();
        }
        let mut ctl = lock(&shared.ctl);
        super::super::phases::step(&mut ctl, super::super::phases::Event::Release);
    }
    lock(&ACTIVE_PLAYERS).clear();
}