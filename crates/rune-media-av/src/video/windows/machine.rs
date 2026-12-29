//! The Windows player's phases as plain data: what its decoder is doing and which picture time
//! the screen holds. [`step`] takes one event and returns what to do; the backend (`mod.rs`)
//! carries the effects out on the UI thread, in the frame that draws the clip.
//!
//! Times are unwrapped seconds: a loop keeps counting past the duration, so a clip's pictures
//! always move forward and the clock never jumps back at the loop point.

use crate::video::Kind;
use crate::video::phases::sanitize_non_neg;
use rune_core::machine::Effects;
use rune_core::time::Instant;

/// How a seek lands on its picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SeekMode {
    /// Decode forward from the preceding keyframe to the target time.
    Exact,
    /// Stop at the first keyframe at or before the target time.
    Keyframe,
}

impl SeekMode {
    pub(super) const fn from_exact(exact: bool) -> Self {
        if exact { Self::Exact } else { Self::Keyframe }
    }

    pub(super) const fn is_exact(self) -> bool {
        matches!(self, Self::Exact)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Phase {
    /// No decoder: never asked for, or let go while undrawn. The surface keeps the picture at
    /// `at`, and opening starts there. `seek` is `Some` when a seek was asked while idle and
    /// still waits for its picture.
    Idle { at: f64, seek: Option<SeekMode> },
    /// The decoder is opening the source. `seeking` is true when opening for a seek.
    Opening { at: f64, play: bool, seeking: bool },
    /// Waiting for the picture at `at`: after opening, a seek, or a stall while playing, when
    /// the clock holds. `play`: playback goes on once it lands. `seeking`: waiting for a seek's
    /// picture (false for initial open or a playback stall).
    Buffering { at: f64, play: bool, seeking: bool },
    /// Pictures follow the clock.
    Playing { clock: Anchor },
    /// The picture at `at` holds.
    Paused { at: f64 },
    /// The last picture showed and the clip doesn't loop.
    Ended { at: f64 },
    Failed,
}

impl Default for Phase {
    fn default() -> Self {
        Phase::Idle { at: 0.0, seek: None }
    }
}

impl Phase {
    /// Whether this phase is still waiting for a seek's picture to land.
    pub(super) fn is_seeking(self) -> bool {
        matches!(
            self,
            Phase::Idle { seek: Some(_), .. }
                | Phase::Opening { seeking: true, .. }
                | Phase::Buffering { seeking: true, .. }
        )
    }

    /// Whether active playback is waiting for the source to open or for buffered media to arrive.
    pub(super) const fn is_buffering(self) -> bool {
        matches!(
            self,
            Phase::Opening { play: true, .. } | Phase::Buffering { play: true, .. }
        )
    }

    /// The phase's stored unwrapped time, for video before any picture showed or non-playing audio.
    pub(super) fn at(self) -> f64 {
        match self {
            Phase::Idle { at, .. }
            | Phase::Opening { at, .. }
            | Phase::Buffering { at, .. }
            | Phase::Paused { at }
            | Phase::Ended { at } => at,
            Phase::Playing { clock } => clock.pos,
            Phase::Failed => 0.0,
        }
    }

    /// Unwrapped media time where a pause (or decoder release) holds at `now`.
    ///
    /// Video holds at the picture on screen (`shown`, falling back to `at()` before any picture
    /// lands). Audio has no pictures, so while playing it evaluates the live playback clock
    /// (preferring `synced_clock` when WASAPI nudged it at the same rate) and otherwise holds at
    /// `at()`.
    pub(super) fn held_at(
        self,
        kind: Kind,
        shown: Option<f64>,
        synced_clock: Option<Anchor>,
        now: Instant,
    ) -> f64 {
        if kind == Kind::Audio {
            return match self {
                Phase::Playing { clock } => {
                    let live = synced_clock
                        .filter(|heard| heard.rate == clock.rate)
                        .unwrap_or(clock);
                    sanitize_non_neg(live.position(now))
                }
                _ => self.at(),
            };
        }
        shown.unwrap_or_else(|| self.at())
    }
}

/// Lead added to the playback clock when resuming from pause: half a display refresh for video
/// picture boundaries, `0.0` for audio (matching `Event::Shown` in `drive`).
pub(super) fn play_lead(kind: Kind, vsync_lead: f64) -> f64 {
    if kind == Kind::Audio { 0.0 } else { vsync_lead }
}

/// Maps an audio clip's unwrapped paused time `at` to its clip-relative handle time
/// (`Control::time`). Clamps to `duration` when not looping, and wraps across loops with
/// `rem_euclid` (matching `live_time`).
pub(super) fn audio_paused_clip_time(at: f64, duration: Option<f64>, looping: bool) -> f64 {
    let at = sanitize_non_neg(at);
    match duration.filter(|d| d.is_finite() && *d > 0.0) {
        Some(duration) if !looping => at.min(duration),
        Some(duration) => at.rem_euclid(duration).min(duration),
        None => at,
    }
}

/// The playback clock: `pos` media seconds at `at`, moving `rate` media seconds per second.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Anchor {
    pub at: Instant,
    pub pos: f64,
    pub rate: f64,
}

impl Anchor {
    pub(crate) fn position(&self, t: Instant) -> f64 {
        match t.checked_duration_since(self.at) {
            Some(d) => self.pos + d.as_secs_f64() * self.rate,
            None => self.pos - self.at.saturating_duration_since(t).as_secs_f64() * self.rate,
        }
    }

    /// When the clock reaches `pos`.
    pub(crate) fn when(&self, pos: f64) -> Instant {
        if !(self.rate > 0.0 && self.rate.is_finite()) {
            return self.at;
        }
        let d = (pos - self.pos) / self.rate;
        let Ok(delta) = std::time::Duration::try_from_secs_f64(d.abs()) else {
            return self.at;
        };
        if d >= 0.0 {
            self.at.checked_add(delta).unwrap_or(self.at)
        } else {
            self.at.checked_sub(delta).unwrap_or(self.at)
        }
    }
}

/// Maximum coded width or height accepted from a Media Foundation video track.
pub(crate) const MAX_MF_VIDEO_DIM: u32 = 16_384;
/// Maximum coded pixel count accepted from a Media Foundation video track (64 megapixels).
pub(crate) const MAX_MF_VIDEO_PIXELS: u64 = 67_108_864;

/// Validates a Media Foundation coded frame size against minimum (`2x2`) and maximum dimension
/// and pixel-count bounds before allocating or decoding buffers.
pub(crate) fn validate_mf_coded_size(coded: (u32, u32)) -> Result<(), String> {
    if coded.0 < 2 || coded.1 < 2 {
        return Err("video track has no size".into());
    }
    if !(2..=MAX_MF_VIDEO_DIM).contains(&coded.0) || !(2..=MAX_MF_VIDEO_DIM).contains(&coded.1) {
        return Err(format!(
            "video track size {}x{} exceeds maximum dimension {MAX_MF_VIDEO_DIM}",
            coded.0, coded.1
        ));
    }
    if u64::from(coded.0).saturating_mul(u64::from(coded.1)) > MAX_MF_VIDEO_PIXELS {
        return Err(format!(
            "video track size {}x{} exceeds maximum pixel count {MAX_MF_VIDEO_PIXELS}",
            coded.0, coded.1
        ));
    }
    Ok(())
}

/// Computes display width from `crop_w` and an optional packed `MF_MT_PIXEL_ASPECT_RATIO`
/// (`numerator << 32 | denominator`), clamping the result into `1..=MAX_MF_VIDEO_DIM`.
pub(crate) fn par_display_width(crop_w: u32, raw_par: Option<u64>) -> u32 {
    let fallback = crop_w.clamp(1, MAX_MF_VIDEO_DIM);
    let Some(raw) = raw_par else {
        return fallback;
    };
    let n = (raw >> 32) as u32;
    let d = raw as u32;
    if n == 0 || d == 0 {
        return fallback;
    }
    let scaled = f64::from(crop_w) * f64::from(n) / f64::from(d);
    if !scaled.is_finite() {
        return fallback;
    }
    scaled.round().clamp(1.0, f64::from(MAX_MF_VIDEO_DIM)) as u32
}

/// Largest Media Foundation timestamp (100 ns ticks) representable exactly in `f64`
/// (`2^63 - 1024 = 9_223_372_036_854_774_784`, strictly below `i64::MAX`).
pub(crate) const MAX_MF_TICKS: i64 = i64::MAX - 1023;
const _: () = assert!((MAX_MF_TICKS as f64) as i64 == MAX_MF_TICKS && MAX_MF_TICKS < i64::MAX);

/// Converts a seek position in seconds to Media Foundation 100 ns ticks, returning `0` for
/// non-finite or non-positive values and clamping overflowing positions into `0..=MAX_MF_TICKS`.
pub(crate) fn seconds_to_mf_ticks(seconds: f64) -> i64 {
    const TICKS_PER_SECOND: f64 = 10_000_000.0;
    if !seconds.is_finite() || seconds <= 0.0 {
        return 0;
    }
    let ticks = seconds * TICKS_PER_SECOND;
    if !ticks.is_finite() || ticks >= MAX_MF_TICKS as f64 {
        return MAX_MF_TICKS;
    }
    ticks as i64
}

/// Minimum audio sample rate (Hz) accepted from a Media Foundation audio stream.
#[cfg_attr(not(all(target_os = "windows", feature = "windows-media")), allow(dead_code))]
pub(crate) const MIN_MF_AUDIO_RATE: u32 = 8_000;
/// Maximum audio sample rate (Hz) accepted from a Media Foundation audio stream.
#[cfg_attr(not(all(target_os = "windows", feature = "windows-media")), allow(dead_code))]
pub(crate) const MAX_MF_AUDIO_RATE: u32 = 384_000;

/// Validates a Media Foundation audio sample rate against `[MIN_MF_AUDIO_RATE, MAX_MF_AUDIO_RATE]`.
#[cfg_attr(not(all(target_os = "windows", feature = "windows-media")), allow(dead_code))]
pub(crate) fn validate_mf_audio_rate(rate: u32) -> Result<(), String> {
    if !(MIN_MF_AUDIO_RATE..=MAX_MF_AUDIO_RATE).contains(&rate) {
        return Err(format!(
            "audio sample rate {rate} Hz outside supported range {MIN_MF_AUDIO_RATE}..={MAX_MF_AUDIO_RATE}"
        ));
    }
    Ok(())
}

/// Converts a Media Foundation presentation duration in 100 ns ticks to seconds, returning `0.0`
/// when the tick count is `0` (unknown) or exceeds `MAX_MF_TICKS`.
#[cfg_attr(not(all(target_os = "windows", feature = "windows-media")), allow(dead_code))]
pub(crate) fn normalize_mf_duration_ticks(ticks: u64) -> f64 {
    const TICKS_PER_SECOND: f64 = 10_000_000.0;
    if ticks == 0 || ticks > MAX_MF_TICKS as u64 {
        return 0.0;
    }
    ticks as f64 / TICKS_PER_SECOND
}

/// Rounds an NV12 layer size up to even pixel dimensions clamped to `2..=MAX_MF_VIDEO_DIM`.
#[cfg_attr(not(all(target_os = "windows", feature = "windows-media")), allow(dead_code))]
pub(crate) fn even_layer_size((w, h): (u32, u32)) -> (u32, u32) {
    ((w.clamp(2, MAX_MF_VIDEO_DIM) + 1) & !1, (h.clamp(2, MAX_MF_VIDEO_DIM) + 1) & !1)
}

/// Clamps an `MF_MT_MINIMUM_DISPLAY_APERTURE` box `(offset_x, offset_y, width, height)` inside
/// `coded` (`>= 2 x 2`), keeping all four coordinates even and at least `2 x 2`.
pub(crate) fn clamp_aperture(
    coded: (u32, u32),
    offset_x: i16,
    offset_y: i16,
    width: i32,
    height: i32,
) -> (u32, u32, u32, u32) {
    if width <= 0 || height <= 0 {
        return (0, 0, (coded.0 & !1).max(2), (coded.1 & !1).max(2));
    }
    let x = (offset_x.max(0) as u32).min(coded.0.saturating_sub(2)) & !1;
    let y = (offset_y.max(0) as u32).min(coded.1.saturating_sub(2)) & !1;
    let w = ((width as u32).min(coded.0 - x) & !1).max(2);
    let h = ((height as u32).min(coded.1 - y) & !1).max(2);
    (x, y, w, h)
}

/// Validates 4:2:0 biplanar (`bpc = 1` for NV12, `bpc = 2` for P010) plane pitch and byte length
/// against `crop` (`(x, y, w, h)`), returning the luma plane row count (`uv` starts at
/// `rows * pitch`) when every luma and chroma row slice lies within `avail` bytes from scanline 0.
pub(crate) fn biplanar_luma_rows(
    pitch: i32,
    avail: usize,
    coded_h: u32,
    crop: (u32, u32, u32, u32),
    bpc: usize,
) -> Option<usize> {
    if !matches!(bpc, 1 | 2) {
        return None;
    }
    let pitch = usize::try_from(pitch).ok().filter(|&p| p > 0)?;
    let (x, y, w, h) = (crop.0 as usize, crop.1 as usize, crop.2 as usize, crop.3 as usize);
    let row_end = x.checked_add(w)?.checked_mul(bpc)?;
    if w < 2 || h < 2 || (x | y | w | h) & 1 != 0 || row_end > pitch {
        return None;
    }
    let y_end = y.checked_add(h)?;
    let inferred = (avail as u64 * 2 / (3 * pitch as u64)) as usize;
    let rows = match inferred {
        0 => (coded_h as usize).max(y_end),
        r => r.max(y_end),
    };
    let total_rows = rows.checked_add(y_end / 2)?;
    (total_rows.checked_mul(pitch)? <= avail).then_some(rows)
}

/// Validates NV12 plane pitch and byte length against `crop` (`(x, y, w, h)`).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn nv12_luma_rows(
    pitch: i32,
    avail: usize,
    coded_h: u32,
    crop: (u32, u32, u32, u32),
) -> Option<usize> {
    biplanar_luma_rows(pitch, avail, coded_h, crop, 1)
}

/// Whether Windows' SDR NV12 DirectComposition video layer (`layer.rs`) can present a picture
/// without losing 10-bit precision, HDR transfer/tone mapping, or wide-gamut primaries.
#[cfg_attr(not(all(target_os = "windows", feature = "windows-media")), allow(dead_code))]
pub(crate) const fn layer_supports_picture(
    format: crate::native_surface::Format,
    color: crate::native_surface::ColorInfo,
) -> bool {
    use crate::native_surface::{Format, Matrix, Transfer};
    matches!(format, Format::Nv12Video | Format::Nv12Full)
        && matches!(color.transfer, Transfer::Srgb)
        && matches!(color.gamut, rune_image::ColorGamut::Srgb)
        && !matches!(color.matrix, Matrix::Bt2020)
}

/// Platform-independent representation of the display-referred SDR `DXGI_COLOR_SPACE_TYPE`
/// configured on Windows' DirectComposition NV12 video layer (`layer.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LayerColorSpace {
    StudioG22Bt601,
    FullG22Bt601,
    StudioG22Bt709,
    FullG22Bt709,
}

/// Maps a decoded clip's YCbCr matrix and nominal-range format to the display-referred `G22`
/// DXGI input color space for `ID3D11VideoContext1::VideoProcessorSetStreamColorSpace1`.
pub(crate) const fn layer_input_space(
    matrix: crate::native_surface::Matrix,
    format: crate::native_surface::Format,
) -> LayerColorSpace {
    use crate::native_surface::{Format, Matrix};
    match (matrix, format) {
        (Matrix::Bt709 | Matrix::Bt2020, Format::Nv12Full | Format::P010Full | Format::AyuvFull | Format::Y410Full) => LayerColorSpace::FullG22Bt709,
        (Matrix::Bt709 | Matrix::Bt2020, _) => LayerColorSpace::StudioG22Bt709,
        (Matrix::Bt601, Format::Nv12Full | Format::P010Full | Format::AyuvFull | Format::Y410Full) => LayerColorSpace::FullG22Bt601,
        (Matrix::Bt601, _) => LayerColorSpace::StudioG22Bt601,
    }
}

/// Maps Media Foundation nominal-range (`MF_MT_VIDEO_NOMINAL_RANGE`) and YCbCr matrix
/// (`MF_MT_YUV_MATRIX`) attributes to Rune's NV12 `Format` and display-referred SDR `ColorInfo`.
///
/// Windows' DirectComposition NV12 video layer (`layer.rs`) presents
/// `DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709`, which DWM composites onto the SDR desktop
/// (`DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709`) at display gamma without inverting the BT.709
/// camera OETF (matching OS players and browsers). Tagging Windows Media Foundation SDR frames
/// with `Transfer::Srgb` keeps the DirectComposition layer, `video.wgsl` (both `srgb_blend`
/// and linear targets), and CPU `nv12` thumbnails at identical brightness while leaving explicit
/// `Transfer::Bt709` `NativeSurface` callers untouched.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn mf_picture_color(
    nominal_range: Option<u32>,
    yuv_matrix: Option<i32>,
    crop_height: u32,
) -> (crate::native_surface::Format, crate::native_surface::ColorInfo) {
    let attrs = MfColorAttrs { nominal_range, yuv_matrix, ..MfColorAttrs::default() };
    let (format, color, _) = mf_picture_color_attrs(attrs, false, crop_height);
    (format, color)
}

/// Raw Media Foundation color and HDR10 luminance attributes read from an `IMFMediaType`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MfColorAttrs {
    pub nominal_range: Option<u32>,
    pub yuv_matrix: Option<i32>,
    pub transfer: Option<u32>,
    pub primaries: Option<u32>,
    /// `MF_MT_MAX_LUMINANCE_LEVEL` (CEA-861.3 `MaxCLL`, in `cd/m²`).
    pub max_cll_nits: Option<u32>,
    /// `MF_MT_MAX_MASTERING_LUMINANCE` (SMPTE ST 2086 mastering peak, in `cd/m²`).
    pub max_mastering_nits: Option<u32>,
}

// Checked against Windows SDK constants in `mf/format.rs`.
const MF_NOMINAL_RANGE_FULL: u32 = 1; // MFNominalRange_0_255
const MF_MATRIX_BT709: i32 = 1; // MFVideoTransferMatrix_BT709
const MF_MATRIX_BT601: i32 = 2; // MFVideoTransferMatrix_BT601
const MF_MATRIX_BT2020_10: i32 = 4; // MFVideoTransferMatrix_BT2020_10
const MF_MATRIX_BT2020_12: i32 = 5; // MFVideoTransferMatrix_BT2020_12
const MF_TRANS_FUNC_2084: u32 = 15; // MFVideoTransFunc_2084 (PQ)
const MF_TRANS_FUNC_HLG: u32 = 16; // MFVideoTransFunc_HLG
const MF_PRIMARIES_BT709: u32 = 2; // MFVideoPrimaries_BT709
const MF_PRIMARIES_BT2020: u32 = 9; // MFVideoPrimaries_BT2020
const MF_PRIMARIES_DCI_P3: u32 = 11; // MFVideoPrimaries_DCI_P3
const MF_PRIMARIES_DISPLAY_P3: u32 = 13; // MFVideoPrimaries_Display_P3

/// Whether a video stream's native metadata asks for 10-bit `MFVideoFormat_P010` output.
///
/// SDR 8-bit streams stay on `MFVideoFormat_NV12`.
#[cfg_attr(not(all(target_os = "windows", feature = "windows-media")), allow(dead_code))]
pub(crate) const fn mf_wants_p010(attrs: MfColorAttrs, ten_bit_profile: bool) -> bool {
    ten_bit_profile
        || matches!(attrs.transfer, Some(MF_TRANS_FUNC_2084 | MF_TRANS_FUNC_HLG))
        || matches!(attrs.primaries, Some(MF_PRIMARIES_BT2020))
        || matches!(attrs.yuv_matrix, Some(MF_MATRIX_BT2020_10 | MF_MATRIX_BT2020_12))
}

/// Maps Media Foundation color and HDR10 luminance attributes to Rune's NV12/P010 `Format`,
/// `ColorInfo`, and optional HDR content peak luminance in `cd/m²` (`MaxCLL` preferred over
/// mastering display max luminance, matching `native_surface::hdr`).
pub(crate) fn mf_picture_color_attrs(
    attrs: MfColorAttrs,
    p010: bool,
    crop_height: u32,
) -> (crate::native_surface::Format, crate::native_surface::ColorInfo, Option<f32>) {
    use crate::native_surface::{ColorInfo, Format, Matrix, Transfer};
    use rune_image::ColorGamut;

    let full = attrs.nominal_range == Some(MF_NOMINAL_RANGE_FULL);
    let format = match (p010, full) {
        (true, true) => Format::P010Full,
        (true, false) => Format::P010Video,
        (false, true) => Format::Nv12Full,
        (false, false) => Format::Nv12Video,
    };
    let transfer = match attrs.transfer {
        Some(MF_TRANS_FUNC_2084) => Transfer::Pq,
        Some(MF_TRANS_FUNC_HLG) => Transfer::Hlg,
        _ => Transfer::Srgb,
    };
    let hdr = matches!(transfer, Transfer::Pq | Transfer::Hlg);
    let gamut = match attrs.primaries {
        Some(MF_PRIMARIES_BT2020) => ColorGamut::Bt2020,
        Some(MF_PRIMARIES_DCI_P3 | MF_PRIMARIES_DISPLAY_P3) => ColorGamut::DisplayP3,
        Some(MF_PRIMARIES_BT709) => ColorGamut::Srgb,
        _ if hdr => ColorGamut::Bt2020,
        _ => ColorGamut::Srgb,
    };
    // Unknown matrices follow HDR/BT.2020 first, then the picture's size (SD is BT.601).
    let matrix = match attrs.yuv_matrix {
        Some(MF_MATRIX_BT601) => Matrix::Bt601,
        Some(MF_MATRIX_BT709) => Matrix::Bt709,
        Some(MF_MATRIX_BT2020_10 | MF_MATRIX_BT2020_12) => Matrix::Bt2020,
        _ if hdr || gamut == ColorGamut::Bt2020 => Matrix::Bt2020,
        _ if crop_height < 720 => Matrix::Bt601,
        _ => Matrix::Bt709,
    };
    let hdr_peak_nits = hdr
        .then(|| {
            attrs
                .max_cll_nits
                .filter(|&n| n > 0)
                .or_else(|| attrs.max_mastering_nits.filter(|&n| n > 0))
                .map(|n| (n as f32).clamp(1.0, rune_image::PQ_PEAK_NITS))
        })
        .flatten();
    (format, ColorInfo { matrix, transfer, gamut }, hdr_peak_nits)
}

pub(super) enum Event {
    /// A frame wants the clip's pictures and no decoder runs.
    Open { play: bool },
    Opened,
    Failed,
    /// The first picture at or after the phase's time reached the surface, at presentation `target`.
    Shown { pts: f64, target: Instant, lead: f64, rate: f64 },
    Play { target: Instant, lead: f64, rate: f64 },
    /// Hold the picture on screen, at `at`.
    Pause { at: f64 },
    Seek { to: f64, exact: bool },
    /// Pause and perform an exact seek to a neighbouring video frame.
    Step { to: f64 },
    Rate { target: Instant, rate: f64 },
    /// Playing, with no picture due and the decoder behind: hold the clock at `at`.
    Stalled { at: f64 },
    /// The last picture showed, at `at`.
    Ended { at: f64 },
    /// Drawn again after a gap with nothing heard: the clock picks up at the picture on screen.
    Resumed { target: Instant, at: f64, lead: f64 },
    /// The decoder let go of the clip.
    Released { at: f64 },
    /// The sound output moved the running clock to where it plays.
    Synced { clock: Anchor },
}

#[derive(Debug, PartialEq)]
pub(super) enum Effect {
    /// Start a decoder at `at`, exact or keyframe-only.
    Open { at: f64, exact: bool },
    /// Move the decoder to `to`, and forget the picture on screen: the seek's replaces it.
    Seek { to: f64, exact: bool },
    /// The clock changed: sound follows it (`None`: silent).
    Clock(Option<Anchor>),
}

/// The clock that shows `pts` at `target`: `lead` ahead of it, so later presentations land
/// mid-way between picture boundaries and a little jitter never shows a picture twice.
fn anchor(target: Instant, pts: f64, lead: f64, rate: f64) -> Anchor {
    Anchor { at: target, pos: pts + lead, rate }
}

pub(super) fn step(phase: &mut Phase, event: Event) -> Effects<Effect> {
    use Phase as P;
    match (*phase, event) {
        (P::Failed, _) => Effects::none(),
        (_, Event::Failed) => {
            *phase = P::Failed;
            Effects::one(Effect::Clock(None))
        }
        (P::Idle { at, seek }, Event::Open { play }) => {
            *phase = P::Opening { at, play, seeking: seek.is_some() };
            Effects::one(Effect::Open { at, exact: seek.is_none_or(SeekMode::is_exact) })
        }
        (P::Opening { at, play, seeking }, Event::Opened) => {
            *phase = P::Buffering { at, play, seeking };
            Effects::none()
        }
        (P::Buffering { play, .. }, Event::Shown { pts, target, lead, rate }) => {
            if play {
                let clock = anchor(target, pts, lead, rate);
                *phase = P::Playing { clock };
                Effects::one(Effect::Clock(Some(clock)))
            } else {
                *phase = P::Paused { at: pts };
                Effects::none()
            }
        }
        (P::Opening { at, seeking, .. }, Event::Play { .. }) => {
            *phase = P::Opening { at, play: true, seeking };
            Effects::none()
        }
        (P::Buffering { at, seeking, .. }, Event::Play { .. }) => {
            *phase = P::Buffering { at, play: true, seeking };
            Effects::none()
        }
        (P::Paused { at }, Event::Play { target, lead, rate }) => {
            let clock = anchor(target, at, lead, rate);
            *phase = P::Playing { clock };
            Effects::one(Effect::Clock(Some(clock)))
        }
        (P::Opening { at, seeking, .. }, Event::Pause { .. }) => {
            *phase = P::Opening { at, play: false, seeking };
            Effects::none()
        }
        (P::Buffering { at, seeking, .. }, Event::Pause { .. }) => {
            *phase = P::Buffering { at, play: false, seeking };
            Effects::none()
        }
        (P::Playing { .. }, Event::Pause { at }) => {
            *phase = P::Paused { at };
            Effects::one(Effect::Clock(None))
        }
        // No decoder to move: the effect forgets the picture on screen, so the clip opens at
        // `to` and shows the seek's picture when it's drawn, playing or not.
        (P::Idle { .. }, Event::Seek { to, exact }) => {
            *phase = P::Idle { at: to, seek: Some(SeekMode::from_exact(exact)) };
            Effects::one(Effect::Seek { to, exact })
        }
        (P::Opening { play, .. }, Event::Seek { to, exact }) => {
            *phase = P::Opening { at: to, play, seeking: true };
            Effects::one(Effect::Seek { to, exact })
        }
        (P::Buffering { play, .. }, Event::Seek { to, exact }) => {
            *phase = P::Buffering { at: to, play, seeking: true };
            Effects::one(Effect::Seek { to, exact })
        }
        (P::Playing { .. }, Event::Seek { to, exact }) => {
            *phase = P::Buffering { at: to, play: true, seeking: true };
            Effects::two(Effect::Clock(None), Effect::Seek { to, exact })
        }
        (P::Paused { .. } | P::Ended { .. }, Event::Seek { to, exact }) => {
            *phase = P::Buffering { at: to, play: false, seeking: true };
            Effects::one(Effect::Seek { to, exact })
        }
        (P::Idle { .. }, Event::Step { to }) => {
            *phase = P::Idle { at: to, seek: Some(SeekMode::Exact) };
            Effects::one(Effect::Seek { to, exact: true })
        }
        (P::Opening { .. }, Event::Step { to }) => {
            *phase = P::Opening { at: to, play: false, seeking: true };
            Effects::one(Effect::Seek { to, exact: true })
        }
        (P::Buffering { .. }, Event::Step { to }) => {
            *phase = P::Buffering { at: to, play: false, seeking: true };
            Effects::one(Effect::Seek { to, exact: true })
        }
        (P::Playing { .. }, Event::Step { to }) => {
            *phase = P::Buffering { at: to, play: false, seeking: true };
            Effects::two(Effect::Clock(None), Effect::Seek { to, exact: true })
        }
        (P::Paused { .. } | P::Ended { .. }, Event::Step { to }) => {
            *phase = P::Buffering { at: to, play: false, seeking: true };
            Effects::one(Effect::Seek { to, exact: true })
        }
        (P::Playing { clock }, Event::Rate { target, rate }) => {
            let clock = Anchor { at: target, pos: clock.position(target), rate };
            *phase = P::Playing { clock };
            Effects::one(Effect::Clock(Some(clock)))
        }
        (P::Playing { .. }, Event::Stalled { at }) => {
            *phase = P::Buffering { at, play: true, seeking: false };
            Effects::one(Effect::Clock(None))
        }
        (P::Playing { .. }, Event::Ended { at }) => {
            *phase = P::Ended { at };
            Effects::one(Effect::Clock(None))
        }
        // The decoder ended with no picture at or past the seek: a playing clip ends where it
        // was asked to stand, a paused one holds there.
        (P::Buffering { play, .. }, Event::Ended { at }) => {
            *phase = if play { P::Ended { at } } else { P::Paused { at } };
            Effects::none()
        }
        (P::Playing { clock }, Event::Synced { clock: heard }) if heard.rate == clock.rate => {
            *phase = P::Playing { clock: heard };
            Effects::none()
        }
        (P::Playing { clock }, Event::Resumed { target, at, lead }) => {
            let clock = anchor(target, at, lead, clock.rate);
            *phase = P::Playing { clock };
            Effects::one(Effect::Clock(Some(clock)))
        }
        (P::Opening { .. } | P::Buffering { .. } | P::Playing { .. } | P::Paused { .. } | P::Ended { .. }, Event::Released { at }) => {
            *phase = P::Idle { at, seek: None };
            Effects::one(Effect::Clock(None))
        }
        _ => Effects::none(),
    }
}

#[cfg(test)]
#[path = "mf_tests.rs"]
mod mf_tests;
#[cfg(test)]
#[cfg_attr(not(all(target_os = "windows", feature = "windows-media")), path = "machine/tests.rs")]
mod tests;
