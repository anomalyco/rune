//! AVFoundation asset opening, metadata, foreign audio decoding (`ogg-audio`), `CMTime` helpers
//! and still-frame decoding through `AVAssetImageGenerator`.

#![allow(unsafe_code)]

use super::reader::VirtualReader;
use super::stream::{self, StreamAsset, StreamHandle};
use super::{Decoded, Native};
use crate::native_surface::{ByteFrame, ColorInfo, Format, Orient};
#[cfg(feature = "ogg-audio")]
use crate::video::foreign;
use crate::video::source::looks_like_hls_url;
use crate::video::thumbnails::{DecodedFrame, ThumbnailPrecision};
use crate::video::{DEFAULT_FRAME, Kind, MediaSource, Meta, VirtualFrameRequest, VirtualPicture};
#[cfg(target_os = "macos")]
use rune_objc::av_foundation::AVURLAssetShouldSupportAliasDataReferencesKey;
use rune_objc::av_foundation::{
    AVAsset, AVAssetImageGenerator, AVAssetReferenceRestrictions, AVAssetTrack,
    AVAssetTrackSegment, AVMediaCharacteristicContainsAlphaChannel, AVMediaTypeAudio,
    AVMediaTypeVideo, AVURLAsset, AVURLAssetReferenceRestrictionsKey,
};
use rune_objc::core_graphics::{
    CGColorSpace, CGContext, CGImage, CGImageAlphaInfo, CGImageByteOrderInfo,
};
use rune_objc::core_media::{CMTime, CMTimeRange};
use rune_objc::foundation::{NSDictionary, NSNumber, NSString, NSURL};
use rune_objc::{AnyObject, CGPoint, CGRect, CGSize, CfRef, Retained, autoreleasepool};
use rune_image::ColorGamut;
use std::borrow::Cow;

/// The source's raw extension without allocating on UTF-8 paths, URLs, or streams.
fn raw_extension(source: &MediaSource) -> Option<Cow<'_, str>> {
    let name: Cow<'_, str> = match source {
        MediaSource::File(path) => path.file_name()?.to_string_lossy(),
        MediaSource::Stream(stream) => {
            let ext = stream.ext();
            return (!ext.is_empty()).then_some(Cow::Borrowed(ext));
        }
        MediaSource::Url(url) => {
            let path = url.split(['?', '#']).next().unwrap_or_default();
            // The last segment of the path, never the host.
            let path = path
                .split_once("://")
                .map_or(path, |(_, rest)| rest.split_once('/').map_or("", |(_, path)| path));
            Cow::Borrowed(path.rsplit('/').next().unwrap_or_default())
        }
    };
    match name {
        Cow::Borrowed(s) => {
            let ext = s.rsplit_once('.')?.1;
            (!ext.is_empty()).then_some(Cow::Borrowed(ext))
        }
        Cow::Owned(s) => {
            let ext = s.rsplit_once('.')?.1;
            (!ext.is_empty()).then(|| Cow::Owned(ext.to_owned()))
        }
    }
}

/// The source's lowercase extension, if any.
#[cfg_attr(not(test), allow(dead_code))]
pub(in crate::video) fn extension(source: &MediaSource) -> Option<String> {
    raw_extension(source).map(|ext| ext.to_ascii_lowercase())
}

fn is_foreign_audio_ext(ext: &str) -> bool {
    const EXTS: &[&str] = &["ogg", "oga", "opus", "webm", "mka", "mkv"];
    EXTS.iter().any(|&e| ext.eq_ignore_ascii_case(e))
}

fn is_unsupported_ext(ext: &str) -> bool {
    const EXTS: &[&str] = &["ogg", "oga", "ogv", "opus", "spx", "webm", "mkv", "mka"];
    EXTS.iter().any(|&e| ext.eq_ignore_ascii_case(e))
}

fn foreign_audio_ext(ext: &str, kind: Kind) -> bool {
    cfg!(feature = "ogg-audio") && kind == Kind::Audio && is_foreign_audio_ext(ext)
}

/// Audio in a container AVFoundation can't read, which `ogg-audio` decodes instead.
#[cfg(feature = "ogg-audio")]
fn foreign_audio(source: &MediaSource, kind: Kind) -> bool {
    kind == Kind::Audio && raw_extension(source).is_some_and(|ext| is_foreign_audio_ext(&ext))
}

/// AVFoundation has no Ogg, WebM or Matroska demuxer; fail at once rather than wait on a load
/// that can only fail.
pub(super) fn unsupported_format(source: &MediaSource, kind: Kind) -> Option<String> {
    let ext = raw_extension(source)?;
    (!foreign_audio_ext(&ext, kind) && is_unsupported_ext(&ext)).then(|| {
        const TAIL: &str = if cfg!(target_os = "ios") {
            " isn't supported on iOS (AVFoundation can't read it); use mp3, m4a, wav, mp4 or mov"
        } else {
            " isn't supported on macOS (AVFoundation can't read it); use mp3, m4a, wav, mp4 or mov"
        };
        // One allocation: lowercase the extension in place instead of a separate `String`.
        let mut msg = String::with_capacity(1 + ext.len() + TAIL.len());
        msg.push('.');
        msg.push_str(&ext);
        msg.make_ascii_lowercase();
        msg.push_str(TAIL);
        msg
    })
}

fn url(source: &MediaSource) -> Result<Retained<NSURL>, String> {
    match source {
        MediaSource::File(path) => {
            let meta = std::fs::metadata(path).map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => format!("no such file: {}", path.display()),
                _ => format!("can't open {}: {e}", path.display()),
            })?;
            if !meta.is_file() {
                return Err(format!("not a file: {}", path.display()));
            }
            let path = std::path::absolute(path).unwrap_or_else(|_| path.clone());
            NSURL::file_url_with_path(&NSString::from_str(&path.to_string_lossy()))
                .ok_or_else(|| format!("invalid file path: {}", path.display()))
        }
        MediaSource::Stream(stream) => {
            Err(format!("in-memory {} media is opened by its stream loader", stream.ext()))
        }
        MediaSource::Url(url) => {
            let parsed = NSURL::with_string(&NSString::from_str(url)).ok_or_else(|| format!("invalid URL: {url}"))?;
            if parsed.is_file_url()
                && let Some(host) = parsed.host()
            {
                let host = host.to_string();
                if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
                    return Err(format!("unsupported file URL host: {url}"));
                }
            }
            Ok(parsed)
        }
    }
}

/// Opens a local `file:` URL with `ForbidAll` reference restrictions so only media data stored
/// inside the container file itself is allowed. Apple's default (`ForbidLocalReferenceToRemote`)
/// leaves `ForbidLocalReferenceToLocal` off, allowing external QuickTime `dref` references to
/// read other local files.
fn local_asset(url: &NSURL) -> Retained<AVURLAsset> {
    let restrictions = NSNumber::new_usize(AVAssetReferenceRestrictions::ForbidAll.0);
    #[cfg(target_os = "macos")]
    let options = {
        let aliases = NSNumber::new_bool(false);
        // SAFETY: `AVURLAssetReferenceRestrictionsKey` (macOS 10.7+) and
        // `AVURLAssetShouldSupportAliasDataReferencesKey` (macOS 10.10+) are immutable static
        // AVFoundation `NSString *` constants, and the values are live `NSNumber` objects.
        unsafe {
            NSDictionary::from_pairs(
                &[AVURLAssetReferenceRestrictionsKey, AVURLAssetShouldSupportAliasDataReferencesKey],
                &[restrictions.as_objc_ptr().cast_const(), aliases.as_objc_ptr().cast_const()],
            )
        }
    };
    #[cfg(target_os = "ios")]
    let options = {
        // SAFETY: `AVURLAssetReferenceRestrictionsKey` (iOS 5.0+) is an immutable static
        // AVFoundation `NSString *` constant, and `restrictions` is a live `NSNumber` object.
        unsafe {
            NSDictionary::from_pairs(
                &[AVURLAssetReferenceRestrictionsKey],
                &[restrictions.as_objc_ptr().cast_const()],
            )
        }
    };
    // SAFETY: `url` is a live `NSURL` and `options` is a live `NSDictionary` of AVURLAsset options.
    unsafe { AVURLAsset::with_url_options(url, Some(&options)) }
}

pub(super) fn asset(source: &MediaSource, headers: &[(String, String)]) -> Result<StreamAsset, String> {
    if let MediaSource::Stream(stream) = source {
        return stream::open(stream);
    }
    let url = url(source)?;
    if matches!(source, MediaSource::File(_)) || url.is_file_url() {
        return Ok(StreamAsset::plain(local_asset(&url)));
    }
    if headers.is_empty() {
        // SAFETY: `url` is a live `NSURL` and `with_url_options` accepts `None` for options.
        return Ok(StreamAsset::plain(unsafe { AVURLAsset::with_url_options(&url, None) }));
    }
    let names: Vec<_> = headers.iter().map(|(name, _)| NSString::from_str(name)).collect();
    let values: Vec<_> = headers.iter().map(|(_, value)| NSString::from_str(value)).collect();
    let name_ptrs: Vec<*const AnyObject> = names.iter().map(NSString::as_objc_ptr).collect();
    let value_ptrs: Vec<*const AnyObject> = values.iter().map(NSString::as_objc_ptr).collect();
    // SAFETY: `name_ptrs` and `value_ptrs` point to live `NSString` instances owned by `names` and `values`.
    let fields = unsafe { NSDictionary::from_pairs(&name_ptrs, &value_ptrs) };
    // Long-standing and widely used, though missing from AVFoundation's headers.
    let key = NSString::from_str("AVURLAssetHTTPHeaderFieldsKey");
    // SAFETY: `key` is a live `NSString` and `fields` is a live `NSDictionary`.
    let options = unsafe { NSDictionary::from_pairs(&[key.as_objc_ptr()], &[fields.as_objc_ptr().cast_const()]) };
    // SAFETY: `url` is a live `NSURL` and `options` is a live `NSDictionary` of HTTP header fields.
    Ok(StreamAsset::plain(unsafe { AVURLAsset::with_url_options(&url, Some(&options)) }))
}

/// Whether `source` is an HLS playlist URL whose tracks AVFoundation populates only once an
/// `AVPlayerItem` loads it.
pub(super) fn is_hls_source(source: &MediaSource) -> bool {
    source.is_live_segments() || matches!(source, MediaSource::Url(url) if looks_like_hls_url(url))
}

/// Opens a clip and reads its facts, blocking. Audio AVFoundation can't read plays from a WAV
/// decoded from it: up front for a foreign extension, or when its own asset has no audio track
/// and its bytes are Ogg or WebM.
pub(super) fn open(source: &MediaSource, headers: &[(String, String)], kind: Kind, decoded: &Decoded) -> Result<(StreamAsset, Meta), String> {
    // AVFoundation lists an HLS playlist's tracks only after an AVPlayerItem loads it, so skip the
    // eager track check and let the ready player item report duration, size, or the load error.
    if is_hls_source(source) {
        let meta = Meta { duration: f64::NAN, size: None, frame: None, sound: kind == Kind::Audio };
        return Ok((asset(source, headers)?, meta));
    }
    let opened = |asset: StreamAsset| meta(&asset, kind).map(|meta| (asset, meta));
    #[cfg(feature = "ogg-audio")]
    {
        let wav = |wav: &foreign::Wav| opened(asset(&MediaSource::File(wav.path().into()), &[])?);
        if foreign_audio(source, kind) {
            return match decoded.get_or_init(|| decode_foreign(source, headers, false)) {
                Ok(Some(decoded)) => wav(decoded),
                Ok(None) => Err("no Ogg or WebM audio".into()),
                Err(e) => Err(e.clone()),
            };
        }
        let own = opened(asset(source, headers)?);
        if own.is_err() && kind == Kind::Audio {
            match decoded.get_or_init(|| decode_foreign(source, headers, true)) {
                Ok(Some(decoded)) => return wav(decoded),
                // Ogg or WebM that didn't decode: say why, not that AVFoundation found nothing.
                Err(e) => return Err(e.clone()),
                Ok(None) => {}
            }
        }
        own
    }
    #[cfg(not(feature = "ogg-audio"))]
    {
        let Decoded = decoded;
        opened(asset(source, headers)?)
    }
}

/// Whether `player_asset` opens a local filesystem file (or a locally decoded temp WAV), where
/// `AVPlayer` has no network stream to buffer.
pub(super) fn is_local(source: &MediaSource, decoded: &Decoded) -> bool {
    #[cfg(feature = "ogg-audio")]
    if matches!(decoded.get(), Some(Ok(Some(_)))) {
        return true;
    }
    #[cfg(not(feature = "ogg-audio"))]
    let Decoded = decoded;
    match source {
        MediaSource::File(_) => true,
        MediaSource::Stream(stream) => !stream.is_live(),
        // Byte prefix: never slices a `str` mid-character (`url[..5]` panics on a non-ASCII byte 5).
        MediaSource::Url(url) => url
            .as_bytes()
            .get(..5)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case(b"file:")),
    }
}

/// The asset a player opens: the decoded WAV once there is one.
pub(super) fn player_asset(source: &MediaSource, headers: &[(String, String)], decoded: &Decoded) -> Result<StreamAsset, String> {
    #[cfg(feature = "ogg-audio")]
    if let Some(Ok(Some(wav))) = decoded.get() {
        return asset(&MediaSource::File(wav.path().into()), &[]);
    }
    #[cfg(not(feature = "ogg-audio"))]
    let Decoded = decoded;
    asset(source, headers)
}

/// Fetches a clip and decodes it to a WAV. When sniffing, bytes that aren't Ogg or WebM give
/// `None`, and a fetch that fails gives `None` too, leaving AVFoundation's error to report.
#[cfg(feature = "ogg-audio")]
fn decode_foreign(source: &MediaSource, headers: &[(String, String)], sniff: bool) -> Result<Option<foreign::Wav>, String> {
    let bytes = match fetch(source, headers) {
        Ok(bytes) => bytes,
        Err(_) if sniff => return Ok(None),
        Err(e) => return Err(e),
    };
    if sniff && !foreign::sniff(&bytes) {
        return Ok(None);
    }
    foreign::Wav::decode(bytes).map(Some)
}

/// A clip's bytes: a file read, or a blocking fetch with its request headers.
#[cfg(feature = "ogg-audio")]
fn fetch(source: &MediaSource, headers: &[(String, String)]) -> Result<Vec<u8>, String> {
    use rune_objc::class;
    use rune_objc::foundation::{NSHTTPURLResponse, NSMutableURLRequest, NSURLConnection};
    match source {
        MediaSource::File(path) => return std::fs::read(path).map_err(|e| format!("can't read {}: {e}", path.display())),
        MediaSource::Stream(stream) => return stream.read_to_end().map_err(|e| format!("can't read the media stream: {e}")),
        MediaSource::Url(_) => {}
    }
    let request_url = url(source)?;
    let request = NSMutableURLRequest::with_url(&request_url);
    for (name, value) in headers {
        request.set_value_for_http_header_field(Some(&NSString::from_str(value)), &NSString::from_str(name));
    }
    let (data, response) = NSURLConnection::send_synchronous_request(&request).map_err(|e| {
        e.map_or_else(|| "request failed".to_owned(), |e| e.localized_description().to_string())
    })?;
    let status = response.and_then(|r| {
        if r.is_kind_of_class(class!(NSHTTPURLResponse)) {
            // SAFETY: verified above that `r` is an instance of `NSHTTPURLResponse`.
            let http = unsafe { &*r.as_ptr().cast::<NSHTTPURLResponse>() };
            Some(http.status_code())
        } else {
            None
        }
    });
    if let Some(status) = status.filter(|s| !(200..300).contains(s)) {
        return Err(format!("HTTP {status}"));
    }
    Ok(data.to_vec())
}

/// Whether `t` is valid and finite (neither invalid, indefinite, nor infinite; `CMTIME_IS_NUMERIC`).
pub(super) fn is_numeric(t: CMTime) -> bool {
    t.is_numeric()
}

pub(super) fn seconds(t: CMTime) -> f64 {
    let s = t.seconds();
    if s.is_finite() { s } else { 0.0 }
}
pub(super) fn cm(seconds: f64) -> CMTime {
    CMTime::with_seconds(seconds, 600_000)
}
pub(super) fn zero() -> CMTime {
    CMTime::ZERO
}
pub(super) fn positive_infinity() -> CMTime {
    CMTime::POSITIVE_INFINITY
}
pub(super) fn same_cm(a: CMTime, b: CMTime) -> bool {
    a.compare(b) == 0
}

/// Returns the first retained [`AVAssetTrack`] matching a static `AVMediaType*` string constant.
///
/// # Safety
/// `media_type` must be null or a valid `NSString *` constant (such as `AVMediaTypeVideo`).
pub(super) unsafe fn first_track(
    asset: &AVAsset,
    media_type: *const AnyObject,
) -> Option<Retained<AVAssetTrack>> {
    // SAFETY: forwarded from caller.
    let media_type = unsafe { NSString::retain_ptr(media_type) }?;
    let first = asset.tracks_with_media_type(&media_type).object_at_index(0)?;
    // SAFETY: `-[AVAsset tracksWithMediaType:]` yields `AVAssetTrack` instances.
    Some(unsafe { first.cast::<AVAssetTrack>() })
}

/// Blocks until the asset's tracks load (a network fetch for URLs).
pub(super) fn meta(asset: &AVURLAsset, kind: Kind) -> Result<Meta, String> {
    let duration = || seconds(asset.duration());
    if kind == Kind::Audio {
        // SAFETY: `AVMediaTypeAudio` is an immutable static AVFoundation `NSString *` constant.
        let audio = unsafe { AVMediaTypeAudio };
        if audio.is_null() {
            return Err("AVMediaTypeAudio unavailable".into());
        }
        // SAFETY: `audio` is the non-null static `AVMediaTypeAudio` constant.
        if unsafe { first_track(asset, audio) }.is_none() {
            return Err("no playable audio track (unreachable, or a format AVFoundation can't read)".into());
        }
        return Ok(Meta { duration: duration(), size: None, frame: None, sound: true });
    }
    // SAFETY: `AVMediaTypeVideo` is an immutable static AVFoundation `NSString *` constant.
    let video = unsafe { AVMediaTypeVideo };
    if video.is_null() {
        return Err("AVMediaTypeVideo unavailable".into());
    }
    // SAFETY: `video` is the non-null static `AVMediaTypeVideo` constant.
    let Some(track) = (unsafe { first_track(asset, video) }) else {
        return Err("no playable video track".into());
    };
    let size = track.natural_size();
    let t = track.preferred_transform();
    let w = (size.width * t.a + size.height * t.c).abs().round();
    let h = (size.width * t.b + size.height * t.d).abs().round();
    let frame = track_frame_duration(&track);
    if w < 1.0 || h < 1.0 {
        return Err("video track has no size".into());
    }
    Ok(Meta { duration: duration(), size: Some((w as u32, h as u32)), frame, sound: has_sound(asset) })
}

fn track_frame_duration(track: &AVAssetTrack) -> Option<f64> {
    let min = seconds(track.min_frame_duration());
    if min.is_finite() && min > 0.0 {
        return Some(min);
    }
    let nominal = f64::from(track.nominal_frame_rate());
    (nominal.is_finite() && nominal > 0.0).then(|| 1.0 / nominal)
}

/// Container duration in seconds from the asset header, used as a fallback if
/// `AVPlayerItem.duration` is still `kCMTimeIndefinite` on the first `ReadyToPlay` frame.
pub(super) fn asset_duration(asset: &AVAsset) -> f64 {
    seconds(asset.duration())
}

/// Nominal seconds per video frame from the first video track (`minFrameDuration`, else
/// `1 / nominalFrameRate`), or `None` when the asset has no video track or no valid positive rate.
pub(super) fn frame_duration(asset: &AVAsset) -> Option<f64> {
    // SAFETY: `AVMediaTypeVideo` is an immutable static AVFoundation `NSString *` constant.
    let track = unsafe { first_track(asset, AVMediaTypeVideo) }?;
    track_frame_duration(&track)
}

/// Whether the asset has a sound track. Blocks until its tracks load.
pub(super) fn has_sound(asset: &AVAsset) -> bool {
    // SAFETY: `AVMediaTypeAudio` is an immutable static AVFoundation `NSString *` constant.
    unsafe { first_track(asset, AVMediaTypeAudio) }.is_some()
}

/// Whether the first video track carries an alpha channel (such as HEVC-with-Alpha `.mov`).
/// Blocks until tracks load; free once an item using the asset is ready to play.
pub(super) fn has_alpha(asset: &AVAsset) -> bool {
    // SAFETY: `AVMediaTypeVideo` is an immutable static AVFoundation `NSString *` constant.
    let Some(track) = (unsafe { first_track(asset, AVMediaTypeVideo) }) else {
        return false;
    };
    // SAFETY: `AVMediaCharacteristicContainsAlphaChannel` is an immutable static AVFoundation
    // `NSString *` constant (macOS 10.15+ / iOS 13+).
    let Some(alpha) = (unsafe { NSString::retain_ptr(AVMediaCharacteristicContainsAlphaChannel) }) else {
        return false;
    };
    track.has_media_characteristic(&alpha)
}

/// Converts premultiplied 8-bit BGRA bytes to straight alpha in place, matching `ByteFrame`'s
/// `Format::Bgra` contract in `video.wgsl`. Opaque pixels (`a == 255`) are untouched.
pub(super) fn unpremultiply_bgra(bytes: &mut [u8]) {
    for px in bytes.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a == 255 {
            continue;
        }
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
            continue;
        }
        let a_u32 = u32::from(a);
        for c in &mut px[..3] {
            let v = (u32::from(*c) * 255 + a_u32 / 2) / a_u32;
            *c = v.min(255) as u8;
        }
    }
}

/// How the first video track's buffers turn upright. Blocks until tracks load; free once an
/// item using the asset is ready to play.
pub(super) fn orient(asset: &AVAsset) -> Orient {
    // SAFETY: `AVMediaTypeVideo` is an immutable static AVFoundation `NSString *` constant.
    let Some(track) = (unsafe { first_track(asset, AVMediaTypeVideo) }) else { return Orient::UP };
    let t = track.preferred_transform();
    Orient::from_transform(t.a, t.b, t.c, t.d)
}

pub(super) fn generator(asset: &AVURLAsset, max: Option<f64>) -> Retained<AVAssetImageGenerator> {
    let g = AVAssetImageGenerator::with_asset(asset);
    g.set_applies_preferred_track_transform(true);
    g.set_requested_time_tolerance_before(zero());
    g.set_requested_time_tolerance_after(zero());
    if let Some(max) = max {
        g.set_maximum_size(CGSize::new(max, max));
    }
    g
}

/// Offset pulled back from a half-open segment's exclusive `end` (60 ticks at `cm`'s 600 kHz
/// timescale) so `AVAssetImageGenerator` targets the segment's final frame rather than the gap.
const SEGMENT_END_EPS: f64 = 1e-4;

fn numeric_range(range: CMTimeRange) -> Option<(f64, f64)> {
    if !range.is_valid() || !range.start.is_numeric() || !range.duration.is_numeric() {
        return None;
    }
    let start = range.start.seconds();
    let duration = range.duration.seconds();
    let end = start + duration;
    if !(start.is_finite() && duration.is_finite() && duration > 0.0 && end.is_finite()) {
        return None;
    }
    let start = start.max(0.0);
    (end > start).then_some((start, end))
}

/// Non-empty presentation time ranges `[start, end)` (in seconds) of the first video track.
/// Blocks until tracks load; free once an item using the asset is ready to play.
pub(super) fn picture_ranges(asset: &AVAsset) -> Vec<(f64, f64)> {
    // SAFETY: `AVMediaTypeVideo` is an immutable static AVFoundation `NSString *` constant.
    let Some(track) = (unsafe { first_track(asset, AVMediaTypeVideo) }) else {
        return Vec::new();
    };
    if let Some(segments) = track.segments() {
        let count = segments.count();
        if count > 0 {
            let mut ranges = Vec::with_capacity(count);
            for i in 0..count {
                let Some(obj) = segments.object_at_index(i) else { continue };
                // SAFETY: `-[AVAssetTrack segments]` yields `AVAssetTrackSegment` instances.
                let seg = unsafe { obj.cast::<AVAssetTrackSegment>() };
                if !seg.is_empty()
                    && let Some(range) = numeric_range(seg.time_mapping().target)
                {
                    ranges.push(range);
                }
            }
            return ranges;
        }
    }
    numeric_range(track.time_range()).into_iter().collect()
}

/// Whether `at` falls inside a non-empty picture range. Returns `true` when `ranges` is empty or
/// `at` is non-finite so unknown tracks (such as HLS) are never treated as gaps.
pub(super) fn has_picture_at(ranges: &[(f64, f64)], at: f64) -> bool {
    ranges.is_empty() || !at.is_finite() || ranges.iter().any(|&(start, end)| at >= start && at < end)
}

fn nearest_picture_range(ranges: &[(f64, f64)], at: f64) -> Option<(f64, f64)> {
    if !at.is_finite() {
        return ranges.first().copied();
    }
    let mut best: Option<((f64, f64), f64)> = None;
    for &(start, end) in ranges {
        if at >= start && at < end {
            return Some((start, end));
        }
        let dist = if at < start { start - at } else { at - end };
        if best.is_none_or(|(_, best_dist)| dist < best_dist) {
            best = Some(((start, end), dist));
        }
    }
    best.map(|(range, _)| range)
}

/// Clamps `at` into the nearest non-empty picture range (ties keep the earlier range).
pub(super) fn nearest_picture_time(ranges: &[(f64, f64)], at: f64) -> f64 {
    let Some((start, end)) = nearest_picture_range(ranges, at) else {
        return at;
    };
    if !at.is_finite() || at < start {
        start
    } else if at >= end {
        (end - SEGMENT_END_EPS).max(start)
    } else {
        at
    }
}

pub(super) fn image(generator: &AVAssetImageGenerator, at: f64) -> Result<(ByteFrame, f64), String> {
    let (cg, pts) = copy_cgimage(generator, at)?;
    Ok((bgra(&cg)?, pts))
}

/// Decodes a poster at `at`, clamping into the nearest non-empty video-track segment when `at`
/// sits in a pictureless gap (such as leading or trailing audio-only spans).
pub(super) fn poster_image(
    generator: &AVAssetImageGenerator,
    ranges: &[(f64, f64)],
    frame_step: f64,
    at: f64,
) -> Result<(ByteFrame, f64), String> {
    let target = nearest_picture_time(ranges, at);
    let (cg, pts) = match copy_cgimage(generator, target) {
        Ok(decoded) => decoded,
        Err(first_err) => {
            let Some((start, end)) = nearest_picture_range(ranges, at) else {
                return Err(first_err);
            };
            let step = if frame_step.is_finite() && frame_step > 0.0 { frame_step } else { DEFAULT_FRAME };
            let last_inside = (end - SEGMENT_END_EPS).max(start);
            let candidates = if at >= end || end - target < step {
                [(end - step * 0.5).max(start), (end - step).max(start)]
            } else if at < start || target - start < step {
                [(start + step * 0.5).min(last_inside), start]
            } else {
                return Err(first_err);
            };
            let mut recovered = None;
            for cand in candidates {
                if (cand - target).abs() > 1e-6
                    && let Ok(decoded) = copy_cgimage(generator, cand)
                {
                    recovered = Some(decoded);
                    break;
                }
            }
            recovered.ok_or(first_err)?
        }
    };
    Ok((bgra(&cg)?, pts))
}

/// Selects the destination colour gamut for `image`: Display P3 for wide-gamut RGB sources
/// (Display P3, Rec.2020, etc.) and sRGB for sRGB, Rec.709, grayscale, or untagged images.
fn image_gamut(image: &CGImage) -> ColorGamut {
    if image.color_space().is_some_and(|space| space.is_wide_gamut_rgb()) {
        ColorGamut::DisplayP3
    } else {
        ColorGamut::Srgb
    }
}

/// Draws `image` into an 8-bpc 32-bpp bitmap context configured with `info`, preserving wide-gamut
/// RGB sources in Display P3 and non-wide-gamut sources in sRGB.
fn draw_cgimage(image: &CGImage, info: u32) -> Result<(u32, u32, Vec<u8>, ColorGamut), String> {
    let (w, h) = (image.width(), image.height());
    if w == 0 || h == 0 {
        return Err("decoded an empty frame".into());
    }
    let gamut = image_gamut(image);
    let mut bytes = vec![0u8; w * h * 4];
    let space = if gamut == ColorGamut::DisplayP3 {
        CGColorSpace::display_p3()
    } else {
        CGColorSpace::srgb()
    };
    // SAFETY: `bytes` has length `w * h * 4` matching 8-bpc 32-bpp `info` with stride `w * 4`, and outlives `context`.
    let context = unsafe { CGContext::new_bitmap(bytes.as_mut_ptr().cast(), w, h, 8, w * 4, space.as_deref(), info) }
        .ok_or("CGBitmapContextCreate failed")?;
    context.draw_image(CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w as f64, h as f64)), Some(image));
    drop(context);
    Ok((w as u32, h as u32, bytes, gamut))
}

/// Draws a decoded image into straight-alpha BGRA bytes (unpremultiplying any translucent pixels
/// to match `ByteFrame`'s `Format::Bgra` contract), preserving Display P3 primaries for wide-gamut
/// sources.
pub(super) fn bgra(image: &CGImage) -> Result<ByteFrame, String> {
    let info = CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0;
    let (width, height, mut bytes, gamut) = draw_cgimage(image, info)?;
    unpremultiply_bgra(&mut bytes);
    Ok(ByteFrame {
        width,
        height,
        format: Format::Bgra,
        color: ColorInfo {
            matrix: crate::native_surface::Matrix::Bt709,
            transfer: crate::native_surface::Transfer::Srgb,
            gamut,
        },
        planes: [bytes, Vec::new()],
    })
}

pub(in crate::video) fn probe(native: &mut Native, source: &MediaSource, headers: &[(String, String)], kind: Kind) -> Result<Meta, String> {
    autoreleasepool(|| {
        let (stream_asset, meta) = open(source, headers, kind, &native.decoded)?;
        if kind == Kind::Video {
            native.virtual_reader = Some(VirtualReader::new(stream_asset, source)?);
        }
        Ok(meta)
    })
}

pub(in crate::video) fn decode(
    native: &mut Native,
    source: &MediaSource,
    headers: &[(String, String)],
    req: VirtualFrameRequest,
) -> Result<(VirtualPicture, f64), String> {
    if native.virtual_reader.is_none() {
        let stream_asset = asset(source, headers)?;
        native.virtual_reader = Some(VirtualReader::new(stream_asset, source)?);
    }
    native.virtual_reader.as_mut().unwrap().decode(req)
}

/// A clip's frame at `at` upright (as posters and headless runs show it), and as its buffer
/// stores it (as the player hands it out) with how that turns upright.
#[cfg(test)]
pub(crate) fn test_frames(source: &MediaSource, at: f64) -> Result<(ByteFrame, ByteFrame, Orient), String> {
    let asset = asset(source, &[])?;
    let raw = generator(&asset, None);
    raw.set_applies_preferred_track_transform(false);
    Ok((image(&generator(&asset, None), at)?.0, image(&raw, at)?.0, orient(&asset)))
}


/// AVFoundation still-frame generator for a single thumbnail batch.
pub(in crate::video) struct ThumbnailDecoder {
    generator: Retained<AVAssetImageGenerator>,
    duration: f64,
    frame_duration: Option<f64>,
    /// Keeps an in-memory stream's loader delegate alive for every decode of the batch.
    _stream: Option<StreamHandle>,
}

/// Opens `source` once on the current worker thread for off-main-thread thumbnail extraction.
pub(in crate::video) fn open_thumbnails(
    source: &MediaSource,
    headers: &[(String, String)],
    max_size: u32,
    precision: ThumbnailPrecision,
) -> Result<ThumbnailDecoder, String> {
    if let Some(err) = unsupported_format(source, Kind::Video) {
        return Err(err);
    }
    autoreleasepool(|| {
        let mut av_asset = asset(source, headers)?;
        let info = meta(&av_asset, Kind::Video)?;
        let generator = AVAssetImageGenerator::with_asset(&av_asset);
        generator.set_applies_preferred_track_transform(true);
        match precision {
            ThumbnailPrecision::Exact => {
                generator.set_requested_time_tolerance_before(zero());
                generator.set_requested_time_tolerance_after(zero());
            }
            ThumbnailPrecision::NearestKeyframe => {
                generator.set_requested_time_tolerance_before(positive_infinity());
                generator.set_requested_time_tolerance_after(positive_infinity());
            }
        }
        // Only cap maximumSize when natural dimensions exceed max_size so AVFoundation never upscales.
        if let Some((nw, nh)) = info.size
            && nw.max(nh) > max_size
        {
            let max = f64::from(max_size);
            generator.set_maximum_size(CGSize::new(max, max));
        }
        let stream = av_asset.take_handle();
        Ok(ThumbnailDecoder { generator, duration: info.duration, frame_duration: info.frame, _stream: stream })
    })
}

impl ThumbnailDecoder {
    pub(in crate::video) fn decode(&mut self, at: f64, max_size: u32, _: ThumbnailPrecision) -> Result<DecodedFrame, String> {
        autoreleasepool(|| {
            let target = if self.duration > 0.0 { at.min(self.duration) } else { at }.max(0.0);
            let (cg, actual_time) = match copy_cgimage(&self.generator, target) {
                Ok(decoded) => decoded,
                Err(first_err) if self.duration > 0.0 => {
                    let fallback = (self.duration - self.frame_duration.unwrap_or(DEFAULT_FRAME)).max(0.0);
                    if let Ok(decoded) = copy_cgimage(&self.generator, fallback) {
                        decoded
                    } else if fallback > 0.0
                        && let Ok(decoded) = copy_cgimage(&self.generator, 0.0)
                    {
                        decoded
                    } else {
                        return Err(first_err);
                    }
                }
                Err(err) => return Err(err),
            };
            let (w, h, bytes, gamut) = rgba(&cg)?;
            let (width, height, rgba) = if w.max(h) > max_size {
                let (tw, th) = rune_image::scaled_dimensions(w, h, max_size);
                // Display P3 shares the sRGB transfer curve, so linear-light downsampling is exact.
                let out = rune_image::downsample_rgba(w, h, &bytes, tw, th)
                    .map_err(|e| e.to_string())?;
                (tw, th, out)
            } else {
                (w, h, bytes)
            };
            Ok(DecodedFrame { width, height, rgba, gamut, actual_time })
        })
    }
}

fn copy_cgimage(generator: &AVAssetImageGenerator, at: f64) -> Result<(CfRef<CGImage>, f64), String> {
    let mut actual = zero();
    let image = generator
        .copy_cg_image_at_time(cm(at), Some(&mut actual))
        .map_err(|e| {
            e.map_or_else(|| "copyCGImageAtTime failed".to_owned(), |e| e.localized_description().to_string())
        })?;
    let s = actual.seconds();
    let pts = if s.is_finite() { s.max(0.0) } else { at.max(0.0) };
    Ok((image, pts))
}

/// Draws a decoded `CGImage` directly into opaque RGBA8 bytes (`PremultipliedLast | Order32Big`),
/// preserving Display P3 primaries for wide-gamut sources.
pub(super) fn rgba(image: &CGImage) -> Result<(u32, u32, Vec<u8>, ColorGamut), String> {
    let info = CGImageAlphaInfo::PremultipliedLast.0 | CGImageByteOrderInfo::Order32Big.0;
    let (w, h, mut bytes, gamut) = draw_cgimage(image, info)?;
    for px in bytes.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    Ok((w, h, bytes, gamut))
}
