//! Synchronous, zero-player AVFoundation metadata probe (`AVURLAsset` + `CMFormatDescription`).

#![allow(unsafe_code)]

use super::asset;
use crate::clock::FrameRate;
use crate::video::chapters::{self, Chapter};
use crate::video::probe::{MediaInfo, gamut_from_cicp_primaries};
use crate::video::stream_info::codec::{
    frame_rate_from_f64, parse_av1c, parse_avcc, parse_clli_be, parse_dovi_config, parse_hvcc,
    parse_mdcv_be, parse_vpcc, video_fourcc_codec,
};
use crate::video::stream_info::{
    self, AudioStreamInfo, ColorPrimaries, ColorRange, ColorTransfer, MatrixCoefficients,
    VideoStreamInfo,
};
use crate::video::{Kind, MediaSource};
use rune_image::ColorGamut;
use rune_objc::av_foundation::{AVAsset, AVAssetTrack, AVMediaTypeVideo};
use rune_objc::cf::{
    CFBoolean, CFBooleanGetTypeID, CFBooleanGetValue, CFData, CFDataGetBytePtr, CFDataGetLength,
    CFDataGetTypeID, CFDictionary, CFDictionaryGetTypeID, CFDictionaryGetValue, CFEqual,
    CFGetTypeID, CFNumber, CFNumberGetTypeID, CFNumberGetValue, CFString, CFStringGetTypeID,
    CFStringRef, CFType, CfRef, CF_NUMBER_SINT32,
};
use rune_objc::core_media::{
    CMFormatDescription, CMTimeRange, kCMFormatDescriptionColorPrimaries_DCI_P3,
    kCMFormatDescriptionColorPrimaries_ITU_R_2020, kCMFormatDescriptionColorPrimaries_P3_D65,
    kCMFormatDescriptionExtension_ColorPrimaries, kCMFormatDescriptionExtension_FullRangeVideo,
    kCMFormatDescriptionExtension_TransferFunction, kCMFormatDescriptionExtension_YCbCrMatrix,
};
use rune_objc::core_video::{
    color_primaries_code_point, transfer_function_code_point, ycbcr_matrix_code_point,
};
use rune_objc::foundation::{NSArray, NSString};
use rune_objc::{AnyObject, Retained, autoreleasepool, msg_send};
use std::ffi::c_void;

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    static kCMFormatDescriptionExtension_BitsPerComponent: CFStringRef;
    static kCMFormatDescriptionExtension_MasteringDisplayColorVolume: CFStringRef;
    static kCMFormatDescriptionExtension_ContentLightLevelInfo: CFStringRef;
    static kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms: CFStringRef;
}

/// Opens `source` with `AVURLAsset` on the caller's thread and reads container metadata without
/// creating an `AVPlayer` or `AVAssetImageGenerator`.
///
/// Local files inherit `AVAssetReferenceRestrictions::ForbidAll` from [`asset::asset`].
/// Unsupported containers (such as `.webm`, `.mkv`, or `.ogg`) fail immediately via
/// [`asset::unsupported_format`] without opening `AVFoundation`.
pub(in crate::video) fn probe_info(source: &MediaSource, headers: &[(String, String)]) -> Result<MediaInfo, String> {
    if let Some(err) = asset::unsupported_format(source, Kind::Video) {
        return Err(err);
    }
    autoreleasepool(|| {
        let av_asset = asset::asset(source, headers)?;
        // SAFETY: `AVMediaTypeVideo` is an immutable static AVFoundation `NSString *` constant.
        let video_type = unsafe { AVMediaTypeVideo };
        if video_type.is_null() {
            return Err("AVMediaTypeVideo unavailable".into());
        }
        // SAFETY: `av_asset` is a live `AVURLAsset` owned on this thread, and `video_type` is
        // the non-null static `AVMediaTypeVideo` constant.
        let mut info = if let Some(video_track) = unsafe { asset::first_track(&av_asset, video_type) } {
            let meta = asset::meta(&av_asset, Kind::Video)?;
            let gamut = track_gamut(&video_track);
            MediaInfo::from_meta(meta, gamut)
        } else {
            let meta = asset::meta(&av_asset, Kind::Audio)
                .map_err(|_| "no playable video or audio track".to_string())?;
            MediaInfo::from_meta(meta, ColorGamut::Srgb)
        };
        info.video_streams = read_video_streams(&av_asset);
        info.audio_streams = super::audio_tracks::inspect_asset(&av_asset)
            .into_iter()
            .map(AudioStreamInfo::from)
            .collect();
        stream_info::enrich_media_info(&mut info, source);
        info.chapters = read_chapters(source, &av_asset);
        Ok(info)
    })
}

/// Reads per-stream video metadata from `av_asset`'s video `AVAssetTrack`s and their
/// `CMFormatDescription` extensions using public AVFoundation / CoreMedia APIs.
pub(super) fn read_video_streams(av_asset: &AVAsset) -> Vec<VideoStreamInfo> {
    // SAFETY: `AVMediaTypeVideo` is an immutable static AVFoundation `NSString *` constant.
    let Some(video_type) = (unsafe { NSString::retain_ptr(AVMediaTypeVideo) }) else {
        return Vec::new();
    };
    let tracks = av_asset.tracks_with_media_type(&video_type);
    let count = tracks.count().min(stream_info::MAX_STREAMS);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let Some(raw) = tracks.object_at_index(i) else { continue };
        // SAFETY: `-[AVAsset tracksWithMediaType:]` yields `AVAssetTrack` instances.
        let track = unsafe { raw.cast::<AVAssetTrack>() };
        out.push(inspect_video_track(&track, out.len()));
    }
    out
}

fn inspect_video_track(track: &AVAssetTrack, index: usize) -> VideoStreamInfo {
    let size = track.natural_size();
    let t = track.preferred_transform();
    let dw = (size.width * t.a + size.height * t.c).abs().round();
    let dh = (size.width * t.b + size.height * t.d).abs().round();
    let display_size =
        (dw >= 1.0 && dh >= 1.0 && dw <= f64::from(u32::MAX) && dh <= f64::from(u32::MAX))
            .then_some((dw as u32, dh as u32));

    let min_dur = track.min_frame_duration();
    let frame_rate = if min_dur.is_numeric() {
        let val = min_dur.value;
        let scale = min_dur.timescale;
        if val > 0 && scale > 0 {
            u32::try_from(val).ok().and_then(|d| FrameRate::new(scale as u32, d))
        } else {
            None
        }
    } else {
        None
    }
    .or_else(|| frame_rate_from_f64(f64::from(track.nominal_frame_rate())));

    // SAFETY: `track` is a live `AVAssetTrack`; `estimatedDataRate` returns `float` bits/sec
    // (public since macOS 10.7 / iOS 4.0).
    let rate: f32 = unsafe { msg_send![track.as_objc_ptr(), estimatedDataRate] };
    let bitrate = (rate.is_finite() && rate >= 1.0 && f64::from(rate) <= u64::MAX as f64)
        .then_some(f64::from(rate).round() as u64);

    let mut info = VideoStreamInfo {
        index,
        id: u64::from(track.track_id() as u32),
        display_size,
        frame_rate,
        bitrate,
        ..VideoStreamInfo::default()
    };

    let descs = track.format_descriptions();
    if let Some(item) = descs.object_at_index(0) {
        // SAFETY: `formatDescriptions` holds CoreFoundation `CMFormatDescription` objects;
        // `retain_if_type` checks `CFGetTypeID`.
        let desc =
            unsafe { CMFormatDescription::retain_if_type(item.as_ptr().cast_const().cast()) };
        if let Some(desc) = desc {
            inspect_video_format_desc(&desc, &mut info);
        }
    }
    info
}

fn inspect_video_format_desc(desc: &CMFormatDescription, info: &mut VideoStreamInfo) {
    let (codec, profile) = video_fourcc_codec(desc.media_sub_type());
    info.codec = codec;
    info.profile = profile;
    if let Some(dims) = desc.video_dimensions()
        && dims.width > 0
        && dims.height > 0
    {
        info.coded_size = Some((dims.width as u32, dims.height as u32));
    }

    // SAFETY: CoreMedia extension keys are immutable static `CFStringRef` constants.
    let (k_prim, k_trans, k_mat, k_range, k_bpc, k_mdcv, k_clli, k_atoms) = unsafe {
        (
            kCMFormatDescriptionExtension_ColorPrimaries,
            kCMFormatDescriptionExtension_TransferFunction,
            kCMFormatDescriptionExtension_YCbCrMatrix,
            kCMFormatDescriptionExtension_FullRangeVideo,
            kCMFormatDescriptionExtension_BitsPerComponent,
            kCMFormatDescriptionExtension_MasteringDisplayColorVolume,
            kCMFormatDescriptionExtension_ContentLightLevelInfo,
            kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms,
        )
    };

    if let Some(val) = ext_value(desc, k_prim)
        && let Some(code) = cf_string_code_point(&val, color_primaries_code_point)
        && let Some(p) = ColorPrimaries::from_cicp(code)
    {
        info.color.set_primaries(p);
    }
    if let Some(val) = ext_value(desc, k_trans)
        && let Some(code) = cf_string_code_point(&val, transfer_function_code_point)
        && let Some(t) = ColorTransfer::from_cicp(code)
    {
        info.color.set_transfer(t);
    }
    if let Some(val) = ext_value(desc, k_mat)
        && let Some(code) = cf_string_code_point(&val, ycbcr_matrix_code_point)
        && let Some(m) = MatrixCoefficients::from_cicp(code)
    {
        info.color.set_matrix(m);
    }
    if let Some(val) = ext_value(desc, k_range)
        && let Some(full) = cf_bool(&val)
    {
        info.color.range = Some(if full { ColorRange::Full } else { ColorRange::Limited });
    }
    if let Some(val) = ext_value(desc, k_bpc)
        && let Some(bits) = cf_i32(&val).and_then(|b| u8::try_from(b).ok()).filter(|&b| b > 0)
    {
        info.bit_depth = Some(bits);
    }
    if let Some(val) = ext_value(desc, k_mdcv)
        && let Some(bytes) = cf_data_bytes(val.as_type_ref())
    {
        info.hdr.mastering_display = parse_mdcv_be(bytes);
    }
    if let Some(val) = ext_value(desc, k_clli)
        && let Some(bytes) = cf_data_bytes(val.as_type_ref())
    {
        info.hdr.content_light_level = parse_clli_be(bytes);
    }
    if let Some(atoms) = ext_value(desc, k_atoms) {
        inspect_extension_atoms(atoms.as_type_ref(), info);
    }
}

fn inspect_extension_atoms(raw: *const c_void, info: &mut VideoStreamInfo) {
    // SAFETY: `raw` is a live `CFTypeRef`; verify it is a `CFDictionary` before indexing.
    if raw.is_null() || unsafe { CFGetTypeID(raw) != CFDictionaryGetTypeID() } {
        return;
    }
    let dict = raw.cast::<CFDictionary>();
    let get_atom = |name: &str| -> Option<&[u8]> {
        let key = CFString::from_str(name);
        // SAFETY: `dict` is a live `CFDictionary` and `key` is a live `CFString`.
        let val = unsafe { CFDictionaryGetValue(dict, key.as_type_ref()) };
        cf_data_bytes(val)
    };
    if let Some(d) = get_atom("avcC") {
        let (p, bd) = parse_avcc(d);
        info.profile = info.profile.take().or(p);
        info.bit_depth = info.bit_depth.or(bd);
    }
    if let Some(d) = get_atom("hvcC") {
        let (p, bd) = parse_hvcc(d);
        info.profile = info.profile.take().or(p);
        info.bit_depth = info.bit_depth.or(bd);
    }
    if let Some(d) = get_atom("av1C") {
        let (p, bd) = parse_av1c(d);
        info.profile = info.profile.take().or(p);
        info.bit_depth = info.bit_depth.or(bd);
    }
    if let Some(d) = get_atom("vpcC") {
        let (p, bd, color) = parse_vpcc(d);
        info.profile = info.profile.take().or(p);
        info.bit_depth = info.bit_depth.or(bd);
        info.color.merge_from(&color);
    }
    for key in ["dvcC", "dvvC", "dvwC"] {
        if info.hdr.dolby_vision.is_none()
            && let Some(d) = get_atom(key)
        {
            info.hdr.dolby_vision = parse_dovi_config(d);
        }
    }
}

fn ext_value(desc: &CMFormatDescription, key: CFStringRef) -> Option<CfRef<CFType>> {
    // SAFETY: `key` is null or a live static `CFStringRef`.
    let key = unsafe { CfRef::from_get_rule(key) }?;
    desc.extension(&key)
}

fn cf_string_code_point(val: &CfRef<CFType>, f: unsafe fn(CFStringRef) -> i32) -> Option<u16> {
    let ptr = val.as_type_ref();
    // SAFETY: `ptr` is a live `CFTypeRef`.
    if unsafe { CFGetTypeID(ptr) != CFStringGetTypeID() } {
        return None;
    }
    // SAFETY: verified above that `ptr`'s runtime `CFTypeID` matches `CFString`.
    let code = unsafe { f(ptr.cast::<CFString>()) };
    u16::try_from(code).ok()
}

fn cf_bool(val: &CfRef<CFType>) -> Option<bool> {
    let ptr = val.as_type_ref();
    // SAFETY: `ptr` is a live `CFTypeRef`; checked against `CFBooleanGetTypeID`.
    if unsafe { CFGetTypeID(ptr) != CFBooleanGetTypeID() } {
        return None;
    }
    // SAFETY: verified `CFBoolean` above.
    Some(unsafe { CFBooleanGetValue(ptr.cast::<CFBoolean>()) != 0 })
}

fn cf_i32(val: &CfRef<CFType>) -> Option<i32> {
    let ptr = val.as_type_ref();
    // SAFETY: `ptr` is a live `CFTypeRef`; checked against `CFNumberGetTypeID`.
    if unsafe { CFGetTypeID(ptr) != CFNumberGetTypeID() } {
        return None;
    }
    let mut out = 0i32;
    // SAFETY: verified `CFNumber` above; `out` is a valid `i32` buffer for `CF_NUMBER_SINT32`.
    let ok = unsafe {
        CFNumberGetValue(ptr.cast::<CFNumber>(), CF_NUMBER_SINT32, (&raw mut out).cast())
    };
    (ok != 0).then_some(out)
}

fn cf_data_bytes<'a>(ptr: *const c_void) -> Option<&'a [u8]> {
    // SAFETY: `ptr` is null or a live `CFTypeRef` borrowed from the caller's retained owner.
    if ptr.is_null() || unsafe { CFGetTypeID(ptr) != CFDataGetTypeID() } {
        return None;
    }
    let data = ptr.cast::<CFData>();
    // SAFETY: verified `CFData` above.
    let len = usize::try_from(unsafe { CFDataGetLength(data) }).ok()?;
    if len == 0 || len > stream_info::MAX_BOX_BYTES {
        return None;
    }
    // SAFETY: verified `CFData` above; immutable `CMFormatDescription` extension data stays valid
    // while the caller holds the owning `CfRef`.
    let bytes = unsafe { CFDataGetBytePtr(data) };
    if bytes.is_null() {
        return None;
    }
    // SAFETY: `bytes` is non-null and valid for `len` bytes.
    Some(unsafe { std::slice::from_raw_parts(bytes, len) })
}

/// Reads chapters from `source` via the bounded container parser first, falling back to
/// AVFoundation's `chapterMetadataGroups` (for example on remote `http(s)://` URLs).
pub(super) fn read_chapters(source: &MediaSource, av_asset: &AVAsset) -> Vec<Chapter> {
    let parsed = chapters::read_source_chapters(source);
    if !parsed.is_empty() || asset::is_hls_source(source) {
        return parsed;
    }
    av_chapters(av_asset)
}

/// Reads embedded chapter markers from `av_asset` using public AVFoundation chapter metadata
/// selectors (`availableChapterLocales` and
/// `chapterMetadataGroupsWithTitleLocale:containingItemsWithCommonKeys:`).
fn av_chapters(av_asset: &AVAsset) -> Vec<Chapter> {
    // SAFETY: `av_asset` is a live `AVAsset`; `availableChapterLocales` returns a `+0`
    // autoreleased `NSArray<NSLocale *>` (macOS 10.7+ / iOS 4.3+).
    let locales_raw: *mut NSArray = unsafe { msg_send![av_asset.as_objc_ptr(), availableChapterLocales] };
    // SAFETY: `locales_raw` is null or a `+0` autoreleased `NSArray`.
    let Some(locales) = (unsafe { Retained::retain_raw(locales_raw) }) else {
        return Vec::new();
    };
    let Some(locale) = locales.object_at_index(0) else {
        return Vec::new();
    };
    let nil_keys: *const AnyObject = std::ptr::null();
    // SAFETY: `av_asset` and `locale` are live; passing `nil` for `commonKeys` is documented to
    // return each group's title metadata item without loading extra items such as artwork.
    let groups_raw: *mut NSArray = unsafe {
        msg_send![
            av_asset.as_objc_ptr(),
            chapterMetadataGroupsWithTitleLocale: locale.as_ptr(),
            containingItemsWithCommonKeys: nil_keys
        ]
    };
    // SAFETY: `groups_raw` is null or a `+0` autoreleased `NSArray<AVTimedMetadataGroup *>`.
    let Some(groups) = (unsafe { Retained::retain_raw(groups_raw) }) else {
        return Vec::new();
    };
    let count = groups.count().min(chapters::MAX_CHAPTERS);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let Some(group) = groups.object_at_index(i) else { continue };
        // SAFETY: `group` is a live `AVTimedMetadataGroup`.
        let range: CMTimeRange = unsafe { msg_send![group.as_ptr(), timeRange] };
        if !range.is_valid() || !range.start.is_numeric() {
            continue;
        }
        let start = range.start.seconds();
        let end = range
            .duration
            .is_numeric()
            .then(|| start + range.duration.seconds())
            .filter(|e| e.is_finite() && *e > start);
        // SAFETY: `group` is a live `AVTimedMetadataGroup`; `items` returns a `+0` `NSArray`.
        let items_raw: *mut NSArray = unsafe { msg_send![group.as_ptr(), items] };
        let mut title = String::new();
        // SAFETY: `items_raw` is null or a `+0` autoreleased `NSArray<AVMetadataItem *>`.
        if let Some(items) = unsafe { Retained::retain_raw(items_raw) } {
            for j in 0..items.count() {
                let Some(item) = items.object_at_index(j) else { continue };
                // SAFETY: `item` is a live `AVMetadataItem`; `commonKey` returns a `+0` `NSString *`.
                let key_raw: *const AnyObject = unsafe { msg_send![item.as_ptr(), commonKey] };
                // SAFETY: `key_raw` is null or a `+0` `NSString *`.
                let is_title = unsafe { NSString::retain_ptr(key_raw) }
                    .is_some_and(|k| k.to_string() == "title");
                if !is_title {
                    continue;
                }
                // SAFETY: `item` is a live `AVMetadataItem`; `stringValue` returns a `+0` `NSString *`.
                let val_raw: *const AnyObject = unsafe { msg_send![item.as_ptr(), stringValue] };
                // SAFETY: `val_raw` is null or a `+0` `NSString *`.
                if let Some(val) = unsafe { NSString::retain_ptr(val_raw) } {
                    title = val.to_string();
                    break;
                }
            }
        }
        out.push(Chapter { start, end, title });
    }
    chapters::normalize(out)
}

/// Inspects a video track's `CMFormatDescription` color-primaries extensions and reports
/// [`ColorGamut::DisplayP3`] when any entry uses Display P3, DCI-P3, or Rec.2020 primaries.
fn track_gamut(track: &AVAssetTrack) -> ColorGamut {
    let descriptions = track.format_descriptions();
    // SAFETY: `kCMFormatDescriptionExtension_ColorPrimaries` is an immutable static `CFStringRef`.
    let Some(key) = (unsafe { CfRef::from_get_rule(kCMFormatDescriptionExtension_ColorPrimaries) }) else {
        return ColorGamut::Srgb;
    };
    for index in 0..descriptions.count() {
        let Some(item) = descriptions.object_at_index(index) else {
            continue;
        };
        // SAFETY: `AVAssetTrack::formatDescriptions` returns CoreFoundation `CMFormatDescription`
        // objects; `retain_if_type` verifies `CFGetTypeID` before returning it.
        let Some(desc) = (unsafe { CMFormatDescription::retain_if_type(item.as_ptr().cast_const().cast()) }) else {
            continue;
        };
        let Some(primaries) = desc.extension(&key) else {
            continue;
        };
        if is_wide_gamut_primaries(&primaries) {
            return ColorGamut::DisplayP3;
        }
    }
    ColorGamut::Srgb
}

fn is_wide_gamut_primaries(primaries: &CFType) -> bool {
    let ptr = std::ptr::from_ref(primaries).cast();
    // SAFETY: CoreMedia color-primary constants are immutable static `CFStringRef`s (null-checked).
    let known_wide = unsafe {
        [
            kCMFormatDescriptionColorPrimaries_P3_D65,
            kCMFormatDescriptionColorPrimaries_DCI_P3,
            kCMFormatDescriptionColorPrimaries_ITU_R_2020,
        ]
        .into_iter()
        .any(|c| !c.is_null() && CFEqual(ptr, c.cast()) != 0)
    };
    if known_wide {
        return true;
    }
    // SAFETY: `primaries` is a live `CFType`; `CFStringGetTypeID` has no preconditions.
    if unsafe { CFGetTypeID(ptr) == CFStringGetTypeID() } {
        // SAFETY: verified above that `primaries`'s runtime `CFTypeID` matches `CFString`.
        let code = unsafe { color_primaries_code_point(ptr.cast::<CFString>()) };
        return gamut_from_cicp_primaries(code) == ColorGamut::DisplayP3;
    }
    false
}