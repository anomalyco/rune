//! Synchronous, zero-player AVFoundation metadata probe (`AVURLAsset` + `CMFormatDescription`).

#![allow(unsafe_code)]

use super::asset;
use crate::video::probe::{MediaInfo, gamut_from_cicp_primaries};
use crate::video::{Kind, MediaSource};
use rune_image::ColorGamut;
use crate::video::chapters::{self, Chapter};
use rune_objc::av_foundation::{AVAsset, AVAssetTrack, AVMediaTypeVideo};
use rune_objc::cf::{CFEqual, CFGetTypeID, CFString, CFStringGetTypeID, CFType, CfRef};
use rune_objc::core_media::{
    CMFormatDescription, CMTimeRange, kCMFormatDescriptionColorPrimaries_DCI_P3,
    kCMFormatDescriptionColorPrimaries_ITU_R_2020, kCMFormatDescriptionColorPrimaries_P3_D65,
    kCMFormatDescriptionExtension_ColorPrimaries,
};
use rune_objc::core_video::color_primaries_code_point;
use rune_objc::foundation::{NSArray, NSString};
use rune_objc::{AnyObject, Retained, autoreleasepool, msg_send};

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
        info.chapters = read_chapters(source, &av_asset);
        Ok(info)
    })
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