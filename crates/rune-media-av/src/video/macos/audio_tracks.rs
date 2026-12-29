//! AVFoundation audio-track enumeration and live switching (macOS and iOS).
//!
//! Uses `AVMediaSelectionGroup` for `AVMediaCharacteristicAudible` (MP4/MOV alternate groups and
//! HLS playlists), falling back to `AVPlayerItem.tracks` (`AVPlayerItemTrack.setEnabled:`) when a
//! container carries multiple audio tracks outside an alternate group.

#![allow(unsafe_code)]

use super::Objects;
use crate::video::Control;
use crate::video::audio_track::{AudioTrackInfo, clean_opt, fourcc_codec};
use crate::video::stream_info::codec::{audio_fourcc_profile, channel_layout_from_core_audio_tag};
use rune_objc::av_foundation::{AVAsset, AVMediaTypeAudio, AVPlayerItem};
use rune_objc::foundation::{NSArray, NSString};
use rune_objc::{AnyObject, BOOL, Retained, from_objc_bool, msg_send, objc_bool};
use std::ffi::c_void;

/// High-bit tag distinguishing `AVPlayerItemTrack` persistent `trackID`s from 0-based
/// `AVMediaSelectionGroup.options` indices.
const ITEM_TRACK_BIT: u64 = 1 << 32;

#[repr(C)]
struct AudioStreamBasicDescription {
    sample_rate: f64,
    format_id: u32,
    format_flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels_per_frame: u32,
    bits_per_channel: u32,
    reserved: u32,
}

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {
    static AVMediaCharacteristicAudible: *const AnyObject;
}

#[repr(C)]
struct AudioChannelLayoutHeader {
    channel_layout_tag: u32,
    channel_bitmap: u32,
    number_channel_descriptions: u32,
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    fn CMFormatDescriptionGetMediaSubType(desc: *const c_void) -> u32;
    fn CMAudioFormatDescriptionGetStreamBasicDescription(
        desc: *const c_void,
    ) -> *const AudioStreamBasicDescription;
    fn CMAudioFormatDescriptionGetChannelLayout(
        desc: *const c_void,
        size_out: *mut usize,
    ) -> *const AudioChannelLayoutHeader;
}

/// Reads audio tracks (and video stream metadata when not yet loaded) once after `objects.item`
/// becomes ready and applies any pending `Player::select_audio_track` request (including a
/// selection preserved across park/unpark).
pub(super) fn sync(
    objects: &Objects,
    read_done: &mut bool,
    applied_gen: &mut u64,
    c: &mut Control,
) {
    let mut force_apply = false;
    if !*read_done {
        *read_done = true;
        if c.kind == crate::video::Kind::Video && c.video_streams.is_empty() {
            let asset = objects.item.asset();
            let streams = super::probe::read_video_streams(&asset);
            if !streams.is_empty() {
                c.merge_video_streams(streams);
            }
        }
        if !c.video_only {
            let (tracks, active) = inspect_item(&objects.item);
            c.set_audio_tracks(tracks, active);
            force_apply = c.audio_tracks.requested.is_some() && c.audio_tracks.requested != active;
        }
    }
    if c.video_only {
        return;
    }
    if !force_apply && c.audio_tracks.request_gen == *applied_gen {
        return;
    }
    *applied_gen = c.audio_tracks.request_gen;
    let Some(id) = c.audio_tracks.requested else { return };

    let mut ok = select_on_item(&objects.item, id);
    if let Some(looper) = &objects.looper {
        for (replica, _) in &looper.outputs {
            ok |= select_on_item(replica, id);
        }
        // SAFETY: `objects.player` is a live `AVPlayer` on the main thread; `currentItem` returns
        // a `+0` autoreleased `AVPlayerItem *` (or nil).
        let cur_raw: *mut AVPlayerItem =
            unsafe { msg_send![objects.player.as_objc_ptr(), currentItem] };
        // SAFETY: `cur_raw` is null or a `+0` autoreleased `AVPlayerItem`.
        if let Some(cur) = unsafe { Retained::retain_raw(cur_raw) }
            && cur.as_objc_ptr() != objects.item.as_objc_ptr()
        {
            ok |= select_on_item(&cur, id);
        }
    }
    if ok {
        c.set_active_audio_track(Some(id));
    } else {
        let (_, actual) = inspect_item(&objects.item);
        c.set_active_audio_track(actual);
    }
}

/// Enumerates audio tracks on an `AVAsset` without creating an `AVPlayerItem`, using the same ID
/// scheme as [`inspect_item`] so `MediaInfo::audio_streams` aligns with `Player::audio_tracks`.
pub(super) fn inspect_asset(asset: &AVAsset) -> Vec<AudioTrackInfo> {
    let (mut group_tracks, _) = inspect_selection_group(None, asset);
    let asset_tracks = inspect_asset_tracks(asset);
    if group_tracks.len() >= 2 || (group_tracks.len() == 1 && asset_tracks.len() <= 1) {
        if group_tracks.len() == asset_tracks.len() {
            for (dst, src) in group_tracks.iter_mut().zip(asset_tracks.iter()) {
                fill_audio_format(dst, src);
            }
        }
        return group_tracks;
    }
    asset_tracks
}

fn fill_audio_format(dst: &mut AudioTrackInfo, src: &AudioTrackInfo) {
    if dst.channels.is_none() {
        dst.channels = src.channels;
    }
    if dst.codec.is_none() {
        dst.codec.clone_from(&src.codec);
    }
    if dst.profile.is_none() {
        dst.profile.clone_from(&src.profile);
    }
    if dst.channel_layout.is_none() {
        dst.channel_layout.clone_from(&src.channel_layout);
    }
    if dst.sample_rate.is_none() {
        dst.sample_rate = src.sample_rate;
    }
    if dst.bitrate.is_none() {
        dst.bitrate = src.bitrate;
    }
}

fn inspect_item(item: &AVPlayerItem) -> (Vec<AudioTrackInfo>, Option<u64>) {
    let asset = item.asset();
    let (mut group_tracks, group_active) = inspect_selection_group(Some(item), &asset);
    let (item_tracks, item_active) = inspect_item_tracks(item);
    if group_tracks.len() >= 2 || (group_tracks.len() == 1 && item_tracks.len() <= 1) {
        if group_tracks.len() == item_tracks.len() {
            for (dst, src) in group_tracks.iter_mut().zip(item_tracks.iter()) {
                fill_audio_format(dst, src);
            }
        }
        return (group_tracks, group_active);
    }
    (item_tracks, item_active)
}

fn audible_group(asset: &AVAsset) -> Option<Retained<AnyObject>> {
    // SAFETY: `AVMediaCharacteristicAudible` is an immutable static AVFoundation `NSString *`.
    let ch = unsafe { AVMediaCharacteristicAudible };
    if ch.is_null() {
        return None;
    }
    // SAFETY: `asset` and `ch` are live; returns a `+0` autoreleased `AVMediaSelectionGroup *`.
    let raw: *mut AnyObject =
        unsafe { msg_send![asset.as_objc_ptr(), mediaSelectionGroupForMediaCharacteristic: ch] };
    // SAFETY: `raw` is null or a `+0` autoreleased `AVMediaSelectionGroup`.
    unsafe { Retained::retain_raw(raw) }
}

fn inspect_selection_group(
    item: Option<&AVPlayerItem>,
    asset: &AVAsset,
) -> (Vec<AudioTrackInfo>, Option<u64>) {
    let Some(group) = audible_group(asset) else {
        return (Vec::new(), None);
    };
    // SAFETY: `group` is a live `AVMediaSelectionGroup`.
    let opts_raw: *mut NSArray = unsafe { msg_send![group.as_ptr(), options] };
    // SAFETY: `opts_raw` is null or a `+0` autoreleased `NSArray<AVMediaSelectionOption *>`.
    let Some(opts) = (unsafe { Retained::retain_raw(opts_raw) }) else {
        return (Vec::new(), None);
    };
    // SAFETY: `group` is a live `AVMediaSelectionGroup`; `defaultOption` is nullable (10.10+/iOS 8+).
    let def_raw: *mut AnyObject = unsafe { msg_send![group.as_ptr(), defaultOption] };
    // SAFETY: `def_raw` is null or a `+0` autoreleased `AVMediaSelectionOption`.
    let default_opt = unsafe { Retained::retain_raw(def_raw) };

    let selected_opt = item.and_then(|item| {
        // SAFETY: `item` is a live `AVPlayerItem`; `currentMediaSelection` is 10.11+/iOS 9+.
        let sel_raw: *mut AnyObject =
            unsafe { msg_send![item.as_objc_ptr(), currentMediaSelection] };
        // SAFETY: `sel_raw` is null or a `+0` autoreleased `AVMediaSelection`.
        unsafe { Retained::retain_raw(sel_raw) }.and_then(|sel| {
            // SAFETY: `sel` and `group` are live; returns nullable `+0` `AVMediaSelectionOption *`.
            let opt_raw: *mut AnyObject = unsafe {
                msg_send![sel.as_ptr(), selectedMediaOptionInMediaSelectionGroup: group.as_ptr()]
            };
            // SAFETY: `opt_raw` is null or a `+0` autoreleased `AVMediaSelectionOption`.
            unsafe { Retained::retain_raw(opt_raw) }
        })
    });

    let mut tracks = Vec::new();
    let mut active = None;
    for i in 0..opts.count() {
        let Some(opt) = opts.object_at_index(i) else { continue };
        // SAFETY: `opt` is a live `AVMediaSelectionOption`.
        let playable: BOOL = unsafe { msg_send![opt.as_ptr(), isPlayable] };
        if !from_objc_bool(playable) {
            continue;
        }
        let id = i as u64;
        // SAFETY: `opt` is a live `AVMediaSelectionOption`; `displayName` returns `+0` `NSString *`.
        let label = retain_string(unsafe { msg_send![opt.as_ptr(), displayName] });
        // SAFETY: `opt` is a live `AVMediaSelectionOption`; `extendedLanguageTag` is nullable.
        let language = retain_string(unsafe { msg_send![opt.as_ptr(), extendedLanguageTag] })
            .or_else(|| option_locale_id(&opt));
        let (codec, profile) = option_codec(&opt);
        let is_default = default_opt.as_ref().is_some_and(|d| objc_eq(&opt, d));
        if selected_opt.as_ref().is_some_and(|s| objc_eq(&opt, s)) {
            active = Some(id);
        }
        tracks.push(AudioTrackInfo {
            id,
            label,
            language,
            codec,
            profile,
            is_default,
            ..AudioTrackInfo::default()
        });
    }
    (tracks, active)
}

fn option_locale_id(opt: &Retained<AnyObject>) -> Option<String> {
    // SAFETY: `opt` is a live `AVMediaSelectionOption`; `locale` returns nullable `NSLocale *`.
    let loc_raw: *mut AnyObject = unsafe { msg_send![opt.as_ptr(), locale] };
    // SAFETY: `loc_raw` is null or a `+0` autoreleased `NSLocale`.
    let loc = unsafe { Retained::retain_raw(loc_raw) }?;
    // SAFETY: `loc` is a live `NSLocale`; `localeIdentifier` returns `+0` `NSString *`.
    retain_string(unsafe { msg_send![loc.as_ptr(), localeIdentifier] })
}

fn option_codec(opt: &Retained<AnyObject>) -> (Option<String>, Option<String>) {
    // SAFETY: `opt` is a live `AVMediaSelectionOption`; `mediaSubTypes` returns `NSArray<NSNumber *>`.
    let raw: *mut NSArray = unsafe { msg_send![opt.as_ptr(), mediaSubTypes] };
    // SAFETY: `raw` is null or a `+0` autoreleased `NSArray`.
    let Some(arr) = (unsafe { Retained::retain_raw(raw) }) else { return (None, None) };
    let Some(first) = arr.object_at_index(0) else { return (None, None) };
    // SAFETY: `first` is a live `NSNumber` holding a FourCC `FourCharCode` (`u32`).
    let code: u32 = unsafe { msg_send![first.as_ptr(), unsignedIntValue] };
    (fourcc_codec(code), audio_fourcc_profile(code))
}

fn inspect_asset_tracks(asset: &AVAsset) -> Vec<AudioTrackInfo> {
    // SAFETY: `AVMediaTypeAudio` is an immutable static AVFoundation `NSString *`.
    let Some(audio_type) = (unsafe { NSString::retain_ptr(AVMediaTypeAudio) }) else {
        return Vec::new();
    };
    let arr = asset.tracks_with_media_type(&audio_type);
    let mut out = Vec::new();
    for i in 0..arr.count().min(64) {
        let Some(at) = arr.object_at_index(i) else { continue };
        if let Some(info) = audio_info_from_asset_track(&at) {
            out.push(info);
        }
    }
    out
}

fn audio_info_from_asset_track(at: &Retained<AnyObject>) -> Option<AudioTrackInfo> {
    // SAFETY: `at` is a live `AVAssetTrack`.
    let playable: BOOL = unsafe { msg_send![at.as_ptr(), isPlayable] };
    if !from_objc_bool(playable) {
        return None;
    }
    // SAFETY: `at` is a live `AVAssetTrack`; `trackID` is `CMPersistentTrackID` (`i32`).
    let track_id: i32 = unsafe { msg_send![at.as_ptr(), trackID] };
    let id = ITEM_TRACK_BIT | u64::from(track_id as u32);
    // SAFETY: `at` is a live `AVAssetTrack`.
    let language = retain_string(unsafe { msg_send![at.as_ptr(), extendedLanguageTag] })
        .or_else(|| {
            // SAFETY: `at` is a live `AVAssetTrack`.
            retain_string(unsafe { msg_send![at.as_ptr(), languageCode] })
        });
    let label = asset_track_title(at);
    let fmt = asset_track_format(at);
    // SAFETY: `at` is a live `AVAssetTrack`; `estimatedDataRate` returns `float` bits/sec.
    let rate: f32 = unsafe { msg_send![at.as_ptr(), estimatedDataRate] };
    let bitrate = (rate.is_finite() && rate >= 1.0 && f64::from(rate) <= u64::MAX as f64)
        .then_some(f64::from(rate).round() as u64);
    // SAFETY: `at` is a live `AVAssetTrack`.
    let is_default = from_objc_bool(unsafe { msg_send![at.as_ptr(), isEnabled] });
    Some(AudioTrackInfo {
        id,
        label,
        language,
        channels: fmt.channels,
        codec: fmt.codec,
        profile: fmt.profile,
        channel_layout: fmt.channel_layout,
        sample_rate: fmt.sample_rate,
        bitrate,
        is_default,
    })
}

fn inspect_item_tracks(item: &AVPlayerItem) -> (Vec<AudioTrackInfo>, Option<u64>) {
    // SAFETY: `AVMediaTypeAudio` is an immutable static AVFoundation `NSString *`.
    let audio_type = unsafe { AVMediaTypeAudio };
    if audio_type.is_null() {
        return (Vec::new(), None);
    }
    // SAFETY: `item` is a live `AVPlayerItem`; `tracks` returns `+0` `NSArray<AVPlayerItemTrack *>`.
    let raw: *mut NSArray = unsafe { msg_send![item.as_objc_ptr(), tracks] };
    // SAFETY: `raw` is null or a `+0` autoreleased `NSArray`.
    let Some(arr) = (unsafe { Retained::retain_raw(raw) }) else {
        return (Vec::new(), None);
    };
    let mut out = Vec::new();
    let mut active = None;
    for i in 0..arr.count() {
        let Some(it) = arr.object_at_index(i) else { continue };
        // SAFETY: `it` is a live `AVPlayerItemTrack`; `assetTrack` returns nullable `AVAssetTrack *`.
        let at_raw: *mut AnyObject = unsafe { msg_send![it.as_ptr(), assetTrack] };
        // SAFETY: `at_raw` is null or a `+0` autoreleased `AVAssetTrack`.
        let Some(at) = (unsafe { Retained::retain_raw(at_raw) }) else { continue };
        if !is_audio_asset_track(&at, audio_type) {
            continue;
        }
        let Some(info) = audio_info_from_asset_track(&at) else { continue };
        // SAFETY: `it` is a live `AVPlayerItemTrack`.
        let enabled = from_objc_bool(unsafe { msg_send![it.as_ptr(), isEnabled] });
        if enabled && active.is_none() {
            active = Some(info.id);
        }
        out.push(info);
    }
    (out, active)
}

fn is_audio_asset_track(at: &Retained<AnyObject>, audio_type: *const AnyObject) -> bool {
    // SAFETY: `at` is a live `AVAssetTrack`; `mediaType` returns `+0` `NSString *`.
    let mt: *const AnyObject = unsafe { msg_send![at.as_ptr(), mediaType] };
    if mt.is_null() {
        return false;
    }
    // SAFETY: `mt` and `audio_type` are live `NSString *` objects.
    from_objc_bool(unsafe { msg_send![mt, isEqualToString: audio_type] })
}

fn asset_track_title(at: &Retained<AnyObject>) -> Option<String> {
    // SAFETY: `at` is a live `AVAssetTrack`; `commonMetadata` returns `NSArray<AVMetadataItem *>`.
    let raw: *mut NSArray = unsafe { msg_send![at.as_ptr(), commonMetadata] };
    // SAFETY: `raw` is null or a `+0` autoreleased `NSArray`.
    let items = unsafe { Retained::retain_raw(raw) }?;
    for i in 0..items.count() {
        let Some(item) = items.object_at_index(i) else { continue };
        // SAFETY: `item` is a live `AVMetadataItem`.
        let key = retain_string(unsafe { msg_send![item.as_ptr(), commonKey] });
        if key.as_deref() == Some("title") {
            // SAFETY: `item` is a live `AVMetadataItem`.
            return retain_string(unsafe { msg_send![item.as_ptr(), stringValue] });
        }
    }
    None
}

#[derive(Default)]
struct AssetAudioFormat {
    channels: Option<u32>,
    sample_rate: Option<u32>,
    channel_layout: Option<String>,
    codec: Option<String>,
    profile: Option<String>,
}

fn asset_track_format(at: &Retained<AnyObject>) -> AssetAudioFormat {
    // SAFETY: `at` is a live `AVAssetTrack`; `formatDescriptions` returns `NSArray`.
    let raw: *mut NSArray = unsafe { msg_send![at.as_ptr(), formatDescriptions] };
    // SAFETY: `raw` is null or a `+0` autoreleased `NSArray`.
    let Some(descs) = (unsafe { Retained::retain_raw(raw) }) else {
        return AssetAudioFormat::default();
    };
    let Some(first) = descs.object_at_index(0) else {
        return AssetAudioFormat::default();
    };
    let ptr = first.as_ptr().cast_const().cast::<c_void>();
    // SAFETY: `first` is a live `CMAudioFormatDescriptionRef` from an audio `AVAssetTrack`.
    let subtype = unsafe { CMFormatDescriptionGetMediaSubType(ptr) };
    // SAFETY: `first` is a live `CMAudioFormatDescriptionRef`; returned pointer is borrowed from
    // `first` (or null) and read before `first` drops.
    let asbd = unsafe { CMAudioFormatDescriptionGetStreamBasicDescription(ptr) };
    let (channels, sample_rate) = if asbd.is_null() {
        (None, None)
    } else {
        // SAFETY: `asbd` was checked non-null and points to a valid `AudioStreamBasicDescription`.
        let (ch, sr) = unsafe { ((*asbd).channels_per_frame, (*asbd).sample_rate) };
        let sr = (sr.is_finite() && sr >= 1.0 && sr <= f64::from(u32::MAX))
            .then_some(sr.round() as u32);
        ((ch > 0).then_some(ch), sr)
    };
    let mut layout_size = 0usize;
    // SAFETY: `first` is a live `CMAudioFormatDescriptionRef`; returned pointer is borrowed from
    // `first` (or null) and `layout_size` receives its byte length.
    let layout = unsafe { CMAudioFormatDescriptionGetChannelLayout(ptr, &mut layout_size) };
    let channel_layout = if !layout.is_null() && layout_size >= size_of::<AudioChannelLayoutHeader>() {
        // SAFETY: `layout` is non-null and at least `AudioChannelLayoutHeader` bytes.
        let (tag, bitmap) = unsafe { ((*layout).channel_layout_tag, (*layout).channel_bitmap) };
        channel_layout_from_core_audio_tag(tag, bitmap)
    } else {
        None
    };
    AssetAudioFormat {
        channels,
        sample_rate,
        channel_layout,
        codec: fourcc_codec(subtype),
        profile: audio_fourcc_profile(subtype),
    }
}

fn select_on_item(item: &AVPlayerItem, id: u64) -> bool {
    if (id & ITEM_TRACK_BIT) != 0 {
        return select_item_track(item, (id & u64::from(u32::MAX)) as u32 as i32);
    }
    let asset = item.asset();
    let Some(group) = audible_group(&asset) else { return false };
    // SAFETY: `group` is a live `AVMediaSelectionGroup`.
    let opts_raw: *mut NSArray = unsafe { msg_send![group.as_ptr(), options] };
    // SAFETY: `opts_raw` is null or a `+0` autoreleased `NSArray`.
    let Some(opts) = (unsafe { Retained::retain_raw(opts_raw) }) else { return false };
    let Ok(idx) = usize::try_from(id) else { return false };
    let Some(opt) = opts.object_at_index(idx) else { return false };
    // SAFETY: `item`, `opt`, and `group` are live on the main thread; `opt` belongs to `group`.
    let (): () = unsafe {
        msg_send![
            item.as_objc_ptr(),
            selectMediaOption: opt.as_ptr(),
            inMediaSelectionGroup: group.as_ptr()
        ]
    };
    true
}

fn select_item_track(item: &AVPlayerItem, target_id: i32) -> bool {
    // SAFETY: `AVMediaTypeAudio` is an immutable static AVFoundation `NSString *`.
    let audio_type = unsafe { AVMediaTypeAudio };
    if audio_type.is_null() {
        return false;
    }
    // SAFETY: `item` is a live `AVPlayerItem`.
    let raw: *mut NSArray = unsafe { msg_send![item.as_objc_ptr(), tracks] };
    // SAFETY: `raw` is null or a `+0` autoreleased `NSArray`.
    let Some(arr) = (unsafe { Retained::retain_raw(raw) }) else { return false };
    let mut audio_items = Vec::new();
    let mut found = false;
    for i in 0..arr.count() {
        let Some(it) = arr.object_at_index(i) else { continue };
        // SAFETY: `it` is a live `AVPlayerItemTrack`.
        let at_raw: *mut AnyObject = unsafe { msg_send![it.as_ptr(), assetTrack] };
        // SAFETY: `at_raw` is null or a `+0` autoreleased `AVAssetTrack`.
        let Some(at) = (unsafe { Retained::retain_raw(at_raw) }) else { continue };
        if !is_audio_asset_track(&at, audio_type) {
            continue;
        }
        // SAFETY: `at` is a live `AVAssetTrack`.
        let tid: i32 = unsafe { msg_send![at.as_ptr(), trackID] };
        if tid == target_id {
            found = true;
        }
        audio_items.push((it, tid));
    }
    if !found {
        return false;
    }
    for (it, tid) in audio_items {
        // SAFETY: `it` is a live `AVPlayerItemTrack` on the main thread.
        let (): () = unsafe { msg_send![it.as_ptr(), setEnabled: objc_bool(tid == target_id)] };
    }
    true
}

fn objc_eq(a: &Retained<AnyObject>, b: &Retained<AnyObject>) -> bool {
    // SAFETY: `a` and `b` are live Objective-C objects.
    from_objc_bool(unsafe { msg_send![a.as_ptr(), isEqual: b.as_ptr()] })
}

fn retain_string(raw: *const AnyObject) -> Option<String> {
    // SAFETY: caller passes null or a `+0` autoreleased `NSString *`.
    let s = unsafe { NSString::retain_ptr(raw) }?;
    clean_opt(s.to_string())
}
