//! Synchronous, zero-player AVFoundation metadata probe (`AVURLAsset` + `CMFormatDescription`).

#![allow(unsafe_code)]

use super::asset;
use crate::video::probe::{MediaInfo, gamut_from_cicp_primaries};
use crate::video::{Kind, MediaSource};
use rune_image::ColorGamut;
use rune_objc::autoreleasepool;
use rune_objc::av_foundation::{AVAssetTrack, AVMediaTypeVideo};
use rune_objc::cf::{CFEqual, CFGetTypeID, CFString, CFStringGetTypeID, CFType, CfRef};
use rune_objc::core_media::{
    CMFormatDescription, kCMFormatDescriptionColorPrimaries_DCI_P3,
    kCMFormatDescriptionColorPrimaries_ITU_R_2020, kCMFormatDescriptionColorPrimaries_P3_D65,
    kCMFormatDescriptionExtension_ColorPrimaries,
};
use rune_objc::core_video::color_primaries_code_point;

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
        if let Some(video_track) = unsafe { asset::first_track(&av_asset, video_type) } {
            let meta = asset::meta(&av_asset, Kind::Video)?;
            let gamut = track_gamut(&video_track);
            return Ok(MediaInfo::from_meta(meta, gamut));
        }
        let meta = asset::meta(&av_asset, Kind::Audio)
            .map_err(|_| "no playable video or audio track".to_string())?;
        Ok(MediaInfo::from_meta(meta, ColorGamut::Srgb))
    })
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