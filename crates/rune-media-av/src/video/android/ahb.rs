//! Pure-Rust policy, clean-aperture crop resolution, delivery state machine, and diagnostics for
//! Android `AHardwareBuffer` (`AImageReader`) video frame delivery.
//!
//! Compiles on every target so cross-platform unit tests exercise path selection, deferred open,
//! dynamic CPU downgrade, and crop math without an Android device or emulator.

use crate::frame::CropRect;
use std::sync::OnceLock;

/// Number of `AImage` slots requested from `AImageReader_newWithUsage`.
///
/// Sized above the legacy 3-slot CPU `ImageReader` and within `rune-media-surface`'s 8-slot
/// `AhbSlotRing` cache so paused, in-flight, and direct-sampled frames can stay alive until
/// `HardwareBuffer::on_release` runs without starving `MediaCodec`.
pub const AHB_READER_MAX_IMAGES: i32 = 5;

/// Android NDK `AIMAGE_FORMAT_PRIVATE` (`0x22`, `HAL_PIXEL_FORMAT_IMPLEMENTATION_DEFINED`).
pub const AIMAGE_FORMAT_PRIVATE: i32 = 0x22;

/// Environment variable forcing the CPU `YUV_420_888` `ImageReader` fallback on Android
/// (`1`/`true`/`on`/`yes`). `RUNE_VIDEO_DECODE=software` also forces CPU delivery.
pub const AHB_FORCE_CPU_ENV: &str = "RUNE_ANDROID_VIDEO_CPU";

/// Why an Android playback session selected the CPU `YUV_420_888` `ImageReader` path instead of
/// GPU-backed `AHardwareBuffer` delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CpuFallbackReason {
    /// Audio-only session; no video output surface is created.
    AudioOnly,
    /// Forced via `RUNE_ANDROID_VIDEO_CPU` or `RUNE_VIDEO_DECODE=software`.
    EnvOverride,
    /// Previously failed `AHardwareBuffer` acquisition, push, or Vulkan import on this player.
    Downgraded,
    /// The Android host is currently presenting through the software `CpuSurface` fallback.
    CpuRenderer,
    /// No presented GPU device has been recorded via `native_surface::note_device` yet.
    DeviceNotReady,
    /// The active GPU device cannot import external/YCbCr `AHardwareBuffer`s (for example GLES,
    /// missing `VK_ANDROID_external_memory_android_hardware_buffer`, or no
    /// `samplerYcbcrConversion`).
    UnsupportedVulkan,
}

impl CpuFallbackReason {
    /// Short stable label for `RUNE_VIDEO_LOG` diagnostics.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AudioOnly => "audio-only",
            Self::EnvOverride => "env-override",
            Self::Downgraded => "downgraded-after-error",
            Self::CpuRenderer => "cpu-renderer",
            Self::DeviceNotReady => "device-not-ready",
            Self::UnsupportedVulkan => "vulkan-ycbcr-unsupported",
        }
    }
}

/// Selected Android video frame delivery path when opening a `RuneMediaPlayer` session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AndroidVideoPath {
    /// Request a runtime-loaded NDK `AImageReader` (`AIMAGE_FORMAT_PRIVATE` +
    /// `AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE`) delivering `HardwareBuffer` frames.
    HardwareBuffer,
    /// Use the CPU `ImageReader(YUV_420_888)` -> `PooledByteFrame` fallback.
    CpuYuv(CpuFallbackReason),
}

impl AndroidVideoPath {
    /// Whether the session should request an `AImageReader` output surface.
    #[must_use]
    pub const fn prefers_hardware_buffer(self) -> bool {
        matches!(self, Self::HardwareBuffer)
    }
}

/// Inputs to [`select_video_path`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AhbPolicyInput {
    pub video_enabled: bool,
    pub force_cpu: bool,
    pub downgraded: bool,
    pub cpu_renderer: bool,
    /// `None` before `native_surface::note_device` has run; `Some(flag)` from
    /// `ImportCapabilities::can_import_external_ycbcr()`.
    pub can_import_external_ycbcr: Option<bool>,
}

/// Chooses between GPU-backed `AHardwareBuffer` delivery and the CPU `YUV_420_888` fallback.
///
/// PowerVR adapters (`ImportCapabilities::prefer_copy`) still use `HardwareBuffer` delivery here;
/// `rune-media-surface` automatically applies its copy/blit strategy on import, and any runtime
/// import failure dynamically downgrades the session to CPU.
#[must_use]
pub const fn select_video_path(input: AhbPolicyInput) -> AndroidVideoPath {
    if !input.video_enabled {
        return AndroidVideoPath::CpuYuv(CpuFallbackReason::AudioOnly);
    }
    if input.force_cpu {
        return AndroidVideoPath::CpuYuv(CpuFallbackReason::EnvOverride);
    }
    if input.downgraded {
        return AndroidVideoPath::CpuYuv(CpuFallbackReason::Downgraded);
    }
    if input.cpu_renderer {
        return AndroidVideoPath::CpuYuv(CpuFallbackReason::CpuRenderer);
    }
    match input.can_import_external_ycbcr {
        Some(true) => AndroidVideoPath::HardwareBuffer,
        Some(false) => AndroidVideoPath::CpuYuv(CpuFallbackReason::UnsupportedVulkan),
        None => AndroidVideoPath::CpuYuv(CpuFallbackReason::DeviceNotReady),
    }
}

/// Whether opening a video session from `apply()` / `preload()` (`!push_video`) should wait until
/// the first `pull()` so `native_surface::note_device` has a chance to publish Vulkan
/// `AHardwareBuffer` capabilities.
#[must_use]
pub const fn should_defer_video_open(
    input: AhbPolicyInput,
    has_session: bool,
    failed: bool,
    push_video: bool,
) -> bool {
    if push_video || has_session || failed {
        return false;
    }
    matches!(select_video_path(input), AndroidVideoPath::CpuYuv(CpuFallbackReason::DeviceNotReady))
}

/// Per-player Android video delivery state tracking active AHB output and one-way downgrade to CPU
/// `YUV_420_888` on runtime failure.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AhbDeliveryState {
    /// No video session has been opened yet.
    #[default]
    Unopened,
    /// Session is delivering CPU `YUV_420_888` frames (either chosen up front, handed off to HLS,
    /// or after Kotlin fell back from `AImageReader` creation/configure).
    Cpu,
    /// Session requested `AImageReader` `AHardwareBuffer` delivery.
    Ahb {
        /// True once at least one `HardwareBuffer` frame has been pushed to `NativeSurface`.
        pushed_any: bool,
    },
    /// Latched one-way fallback after an AHB acquisition, push, or Vulkan import failure.
    Downgraded,
}

impl AhbDeliveryState {
    /// State recorded when a new session opens with `path`.
    #[must_use]
    pub const fn on_session_opened(self, path: AndroidVideoPath) -> Self {
        if matches!(self, Self::Downgraded) {
            return Self::Downgraded;
        }
        if path.prefers_hardware_buffer() {
            Self::Ahb { pushed_any: false }
        } else {
            Self::Cpu
        }
    }

    /// True while the player is currently attempting `AHardwareBuffer` delivery.
    #[must_use]
    pub const fn is_ahb(self) -> bool {
        matches!(self, Self::Ahb { .. })
    }

    /// True once the player has permanently downgraded to CPU `YUV_420_888`.
    #[must_use]
    pub const fn is_downgraded(self) -> bool {
        matches!(self, Self::Downgraded)
    }

    /// True when a `NativeSurface::last_error()` observed on `pull()` indicates an AHB import
    /// failure that should trigger a downgrade to CPU `YUV_420_888`.
    #[must_use]
    pub const fn should_downgrade_on_surface_error(self, has_surface_error: bool) -> bool {
        matches!(self, Self::Ahb { pushed_any: true }) && has_surface_error
    }

    /// Transitions after pushing an `AHardwareBuffer` frame; returns `true` on the first push.
    pub fn note_ahb_pushed(&mut self) -> bool {
        match *self {
            Self::Ahb { pushed_any: false } => {
                *self = Self::Ahb { pushed_any: true };
                true
            }
            _ => false,
        }
    }

    /// Transitions when a CPU frame arrives on a session that requested AHB (for example, when
    /// `libmediandk.so` was absent, `MediaCodec.configure` fell back, or the URL handed off to
    /// `RuneHlsEngine`). Returns `true` when transitioning out of `Ahb`.
    pub fn note_cpu_frame(&mut self) -> bool {
        if matches!(*self, Self::Ahb { .. }) {
            *self = Self::Cpu;
            true
        } else {
            false
        }
    }
}

/// Parses a boolean override value (`1`, `true`, `on`, `yes`, case-insensitive, trimmed).
#[must_use]
pub fn parse_env_bool(raw: Option<&str>) -> bool {
    let Some(val) = raw.map(str::trim) else {
        return false;
    };
    val == "1"
        || val.eq_ignore_ascii_case("true")
        || val.eq_ignore_ascii_case("on")
        || val.eq_ignore_ascii_case("yes")
}

/// Parses `RUNE_ANDROID_VIDEO_CPU` and `RUNE_VIDEO_DECODE` overrides into a single force-CPU flag.
#[must_use]
pub fn force_cpu_from_env_values(android_cpu: Option<&str>, video_decode: Option<&str>) -> bool {
    parse_env_bool(android_cpu)
        || video_decode.is_some_and(|v| {
            let trimmed = v.trim();
            trimmed.eq_ignore_ascii_case("software") || trimmed.eq_ignore_ascii_case("cpu")
        })
}

/// Returns `true` when environment variables force the Android CPU `YUV_420_888` fallback.
#[must_use]
pub fn force_cpu_env() -> bool {
    static FORCED: OnceLock<bool> = OnceLock::new();
    *FORCED.get_or_init(|| {
        let android_cpu = rune_core::env::var(AHB_FORCE_CPU_ENV);
        let video_decode = rune_core::env::var("RUNE_VIDEO_DECODE");
        force_cpu_from_env_values(android_cpu.as_deref(), video_decode.as_deref())
    })
}

/// Returns `true` when `RUNE_VIDEO_LOG` is enabled (any non-empty value other than `"0"`).
#[must_use]
pub fn video_log_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        rune_core::env::var_os("RUNE_VIDEO_LOG").is_some_and(|v| !v.is_empty() && v != "0")
    })
}

/// Emits an Android video diagnostic line when `RUNE_VIDEO_LOG` is enabled.
#[inline]
pub fn log_video(args: std::fmt::Arguments<'_>) {
    if video_log_enabled() {
        rune_core::eprintln_lossy!("rune video (android): {args}");
    }
}

fn crop_from_exclusive_bounds(
    coded_size: [u32; 2],
    left: i64,
    top: i64,
    right: i64,
    bottom: i64,
) -> Option<CropRect> {
    let coded_w = i64::from(coded_size[0]);
    let coded_h = i64::from(coded_size[1]);
    if coded_w <= 0 || coded_h <= 0 {
        return None;
    }
    if left < 0 || top < 0 || right <= left || bottom <= top {
        return None;
    }
    if right > coded_w || bottom > coded_h {
        return None;
    }
    let width = u32::try_from(right - left).ok()?;
    let height = u32::try_from(bottom - top).ok()?;
    let x = u32::try_from(left).ok()?;
    let y = u32::try_from(top).ok()?;
    if x == 0 && y == 0 && width == coded_size[0] && height == coded_size[1] {
        return None;
    }
    Some(CropRect::new(x, y, width, height))
}

/// Resolves a clean-aperture [`CropRect`] inside `coded_size` from `AImage_getCropRect`
/// (exclusive `[left, top, right, bottom)`) and `MediaFormat` `crop-*` keys (inclusive
/// `[left, top, right, bottom]`).
///
/// Returns `None` when the active region matches the full coded buffer or when no candidate rect
/// is valid within `coded_size` (so bogus vendor metadata never drops a valid frame). Prefers a
/// non-full `image_crop`, falling back to `format_crop_inclusive` when `image_crop` is absent or
/// covers the full buffer.
#[must_use]
pub fn resolve_ahb_crop(
    coded_size: [u32; 2],
    image_crop: Option<[i32; 4]>,
    format_crop_inclusive: Option<[i32; 4]>,
) -> Option<CropRect> {
    if let Some([l, t, r, b]) = image_crop
        && let Some(crop) = crop_from_exclusive_bounds(
            coded_size,
            i64::from(l),
            i64::from(t),
            i64::from(r),
            i64::from(b),
        )
    {
        return Some(crop);
    }
    if let Some([l, t, r, b]) = format_crop_inclusive {
        return crop_from_exclusive_bounds(
            coded_size,
            i64::from(l),
            i64::from(t),
            i64::from(r) + 1,
            i64::from(b) + 1,
        );
    }
    None
}

/// Parses a `MediaFormat` `crop-*` 4-tuple from JNI where negative values indicate an absent key.
#[must_use]
pub const fn format_crop_from_jni(left: i32, top: i32, right: i32, bottom: i32) -> Option<[i32; 4]> {
    if left >= 0 && top >= 0 && right >= left && bottom >= top {
        Some([left, top, right, bottom])
    } else {
        None
    }
}
