//! GStreamer `GstStreamCollection` audio-track parsing and `select-streams` dispatch.

#![allow(unsafe_code)]

use super::GstElementRef;
use crate::clock::FrameRate;
use crate::native_surface::Orient;
use crate::video::linux::orient::{parse_image_orientation, upright_size};
use crate::video::audio_track::{AudioTrackInfo, clean_opt, gst_caps_codec};
use crate::video::linux::abi::{
    GST_STREAM_FLAG_SELECT, GST_STREAM_TYPE_AUDIO, GST_STREAM_TYPE_VIDEO, GstApi,
};
use crate::video::stream_info::codec::{
    gst_video_caps_codec, parse_gst_colorimetry, parse_gst_content_light_level,
    parse_gst_hdr10_plus, parse_gst_mastering_display,
};
use crate::video::stream_info::{MAX_STREAMS, VideoStreamInfo};
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::ptr;

const MAX_AUDIO_TRACKS: usize = 64;

/// Audio tracks (paired with GStreamer `stream-id`s), video streams, and the primary video
/// `stream-id` parsed from a `playbin3` `stream-collection` message.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct GstStreamInfo {
    pub(crate) audio: Vec<(AudioTrackInfo, String)>,
    pub(crate) video: Vec<VideoStreamInfo>,
    pub(crate) video_id: Option<String>,
    pub(crate) video_orient: Option<Orient>,
}

/// Parses a `GstStreamCollection*` into `(has_audio, GstStreamInfo)`.
///
/// # Safety
/// `coll` must be a live, non-null `GstStreamCollection*`, and `api`'s
/// `gst_stream_collection_get_size`, `gst_stream_collection_get_stream`, and
/// `gst_stream_get_stream_type` pointers must be `Some`.
pub(super) unsafe fn parse_stream_collection(
    api: GstApi,
    coll: *mut c_void,
) -> (bool, GstStreamInfo) {
    let (Some(coll_size), Some(coll_stream), Some(stream_type)) = (
        api.gst_stream_collection_get_size,
        api.gst_stream_collection_get_stream,
        api.gst_stream_get_stream_type,
    ) else {
        return (false, GstStreamInfo::default());
    };
    let mut has_audio = false;
    let mut info = GstStreamInfo::default();
    // SAFETY: `coll` is a live `GstStreamCollection*`; returned streams are transfer-none.
    let n = unsafe { coll_size(coll) };
    for i in 0..n {
        // SAFETY: `i < n` on a live `GstStreamCollection*`.
        let s = unsafe { coll_stream(coll, i) };
        if s.is_null() {
            continue;
        }
        // SAFETY: `s` is a live `GstStream*`.
        let stype = unsafe { stream_type(s) };
        let sid = stream_id(api, s);
        if (stype & GST_STREAM_TYPE_VIDEO) != 0 {
            if info.video_id.is_none() {
                info.video_id = sid.clone();
            }
            if info.video.len() < MAX_STREAMS {
                let idx = info.video.len();
                let (vinfo, orient) = parse_video_stream(api, s, idx);
                if idx == 0 {
                    info.video_orient = orient;
                }
                info.video.push(vinfo);
            }
        }
        if (stype & GST_STREAM_TYPE_AUDIO) == 0 {
            continue;
        }
        has_audio = true;
        if info.audio.len() >= MAX_AUDIO_TRACKS {
            continue;
        }
        let Some(sid) = sid else { continue };
        let is_default = api.gst_stream_get_stream_flags.is_some_and(|f| {
            // SAFETY: `s` is a live `GstStream*`.
            (unsafe { f(s) } & GST_STREAM_FLAG_SELECT) != 0
        });
        let tags = stream_tags(api, s, c"audio-codec");
        let caps = audio_stream_caps(api, s);
        let id = info.audio.len() as u64;
        info.audio.push((
            AudioTrackInfo {
                id,
                label: tags.label,
                language: tags.language,
                channels: caps.channels,
                codec: caps.codec.or(tags.codec),
                profile: caps.profile,
                channel_layout: None,
                sample_rate: caps.sample_rate,
                bitrate: tags.bitrate,
                is_default,
            },
            sid,
        ));
    }
    (has_audio, info)
}

fn stream_id(api: GstApi, stream: *mut c_void) -> Option<String> {
    let get_id = api.gst_stream_get_stream_id?;
    // SAFETY: `stream` is a live `GstStream*`; returned string is transfer-none and NUL-terminated.
    let ptr = unsafe { get_id(stream) };
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `ptr` is non-null and NUL-terminated for the lifetime of `stream`.
    let s = unsafe { CStr::from_ptr(ptr) }.to_str().ok()?;
    (!s.is_empty()).then(|| s.to_owned())
}

#[derive(Default)]
struct ParsedTags {
    label: Option<String>,
    language: Option<String>,
    codec: Option<String>,
    bitrate: Option<u64>,
    orient: Option<Orient>,
}

/// Reads a string tag from a live, non-null `GstTagList*`.
///
/// # Safety
/// `tags` must be a live, non-null `GstTagList*`.
unsafe fn tag_list_string(api: GstApi, tags: *const c_void, key: &CStr) -> Option<String> {
    let get_str = api.gst_tag_list_get_string?;
    let mut out: *mut c_char = ptr::null_mut();
    // SAFETY: `tags` is a live `GstTagList*`, `key` is NUL-terminated; `out` is `g_free`-owned.
    let ok = unsafe { get_str(tags, key.as_ptr(), &mut out) } != 0;
    if !ok || out.is_null() {
        return None;
    }
    // SAFETY: `out` is a non-null NUL-terminated GLib-allocated string.
    let val = unsafe { CStr::from_ptr(out) }.to_string_lossy().into_owned();
    // SAFETY: `out` was allocated by `gst_tag_list_get_string`.
    unsafe { (api.g_free)(out.cast()) };
    clean_opt(val)
}

/// Reads and parses `GST_TAG_IMAGE_ORIENTATION` (`"image-orientation"`) from a `GstTagList*`.
///
/// # Safety
/// `tags` must be a live, non-null `GstTagList*`.
pub(super) unsafe fn tag_list_image_orientation(api: GstApi, tags: *const c_void) -> Option<Orient> {
    // SAFETY: caller guarantees `tags` is a live, non-null `GstTagList*`.
    let raw = unsafe { tag_list_string(api, tags, c"image-orientation") }?;
    parse_image_orientation(&raw)
}

fn stream_tags(api: GstApi, stream: *mut c_void, codec_key: &CStr) -> ParsedTags {
    let Some(get_tags) = api.gst_stream_get_tags else {
        return ParsedTags::default();
    };
    // SAFETY: `stream` is a live `GstStream*`; returned `GstTagList*` is transfer-full (or NULL).
    let tags = unsafe { get_tags(stream) };
    if tags.is_null() {
        return ParsedTags::default();
    }
    // SAFETY: `tags` is a live, non-null `GstTagList*`.
    let read_str = |key: &CStr| unsafe { tag_list_string(api, tags, key) };
    let read_uint = |key: &CStr| -> Option<u64> {
        let get_u = api.gst_tag_list_get_uint?;
        let mut out: c_uint = 0;
        // SAFETY: `tags` is a live `GstTagList*` and `key` is NUL-terminated.
        (unsafe { get_u(tags, key.as_ptr(), &mut out) } != 0 && out > 0).then_some(u64::from(out))
    };
    let parsed = ParsedTags {
        label: read_str(c"title"),
        language: read_str(c"language-code"),
        codec: read_str(codec_key),
        bitrate: read_uint(c"bitrate").or_else(|| read_uint(c"nominal-bitrate")),
        orient: read_str(c"image-orientation").as_deref().and_then(parse_image_orientation),
    };
    // SAFETY: `tags` is an owned `GstTagList*` (`GstMiniObject` subclass).
    unsafe { (api.gst_mini_object_unref)(tags) };
    parsed
}

fn struct_int(api: GstApi, st: *const c_void, key: &CStr) -> Option<i32> {
    let mut v: c_int = 0;
    // SAFETY: `st` is a live `GstStructure*` and `key` is NUL-terminated.
    (unsafe { (api.gst_structure_get_int)(st, key.as_ptr(), &mut v) } != 0).then_some(v)
}

fn struct_uint(api: GstApi, st: *const c_void, key: &CStr) -> Option<u32> {
    if let Some(get_u) = api.gst_structure_get_uint {
        let mut v: c_uint = 0;
        // SAFETY: `st` is a live `GstStructure*` and `key` is NUL-terminated.
        if unsafe { get_u(st, key.as_ptr(), &mut v) } != 0 {
            return Some(v);
        }
    }
    struct_int(api, st, key).and_then(|v| u32::try_from(v).ok())
}

fn struct_str(api: GstApi, st: *const c_void, key: &CStr) -> Option<String> {
    // SAFETY: `st` is a live `GstStructure*`; returned string is borrowed (or NULL).
    let p = unsafe { (api.gst_structure_get_string)(st, key.as_ptr()) };
    if p.is_null() {
        return None;
    }
    // SAFETY: `p` is non-null and NUL-terminated for the lifetime of `st`.
    clean_opt(unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
}

fn struct_fraction(api: GstApi, st: *const c_void, key: &CStr) -> Option<(u32, u32)> {
    let (mut n, mut d) = (0 as c_int, 0 as c_int);
    // SAFETY: `st` is a live `GstStructure*` and `key` is NUL-terminated.
    if unsafe { (api.gst_structure_get_fraction)(st, key.as_ptr(), &mut n, &mut d) } != 0
        && n > 0
        && d > 0
    {
        Some((n as u32, d as u32))
    } else {
        None
    }
}

fn with_first_caps_struct<T>(
    api: GstApi,
    stream: *mut c_void,
    f: impl FnOnce(*const c_void) -> T,
) -> Option<T> {
    let get_caps = api.gst_stream_get_caps?;
    // SAFETY: `stream` is a live `GstStream*`; returned `GstCaps*` is transfer-full (or NULL).
    let caps = unsafe { get_caps(stream) };
    if caps.is_null() {
        return None;
    }
    // SAFETY: `caps` is a live `GstCaps*`.
    let out = if unsafe { (api.gst_caps_get_size)(caps) } > 0 {
        // SAFETY: index 0 is within `caps` size; returned `GstStructure*` is borrowed.
        let st = unsafe { (api.gst_caps_get_structure)(caps, 0) };
        (!st.is_null()).then(|| f(st))
    } else {
        None
    };
    // SAFETY: `caps` is an owned `GstCaps*` (`GstMiniObject` subclass).
    unsafe { (api.gst_mini_object_unref)(caps) };
    out
}

#[derive(Default)]
struct ParsedAudioCaps {
    channels: Option<u32>,
    sample_rate: Option<u32>,
    codec: Option<String>,
    profile: Option<String>,
}

fn audio_stream_caps(api: GstApi, stream: *mut c_void) -> ParsedAudioCaps {
    with_first_caps_struct(api, stream, |st| {
        let channels = struct_int(api, st, c"channels").and_then(|c| u32::try_from(c).ok()).filter(|&c| c > 0);
        let sample_rate = struct_int(api, st, c"rate").and_then(|r| u32::try_from(r).ok()).filter(|&r| r > 0);
        let profile = struct_str(api, st, c"profile")
            .or_else(|| struct_str(api, st, c"base-profile"))
            .map(|p| p.to_ascii_lowercase());
        let codec = api.gst_structure_get_name.and_then(|get_name| {
            // SAFETY: `st` is a live `GstStructure*`; returned name is borrowed.
            let name_ptr = unsafe { get_name(st) };
            if name_ptr.is_null() {
                return None;
            }
            // SAFETY: `name_ptr` is non-null and NUL-terminated.
            let name = unsafe { CStr::from_ptr(name_ptr) }.to_string_lossy();
            gst_caps_codec(&name, struct_int(api, st, c"mpegversion"), struct_int(api, st, c"layer"))
        });
        ParsedAudioCaps { channels, sample_rate, codec, profile }
    })
    .unwrap_or_default()
}

fn parse_video_stream(
    api: GstApi,
    stream: *mut c_void,
    index: usize,
) -> (VideoStreamInfo, Option<Orient>) {
    let tags = stream_tags(api, stream, c"video-codec");
    let mut info = VideoStreamInfo {
        index,
        id: index as u64,
        bitrate: tags.bitrate,
        ..VideoStreamInfo::default()
    };
    with_first_caps_struct(api, stream, |st| {
        if let Some(get_name) = api.gst_structure_get_name {
            // SAFETY: `st` is a live `GstStructure*`; returned name is borrowed.
            let name_ptr = unsafe { get_name(st) };
            if !name_ptr.is_null() {
                // SAFETY: `name_ptr` is non-null and NUL-terminated.
                let name = unsafe { CStr::from_ptr(name_ptr) }.to_string_lossy();
                info.codec = gst_video_caps_codec(&name, struct_int(api, st, c"mpegversion"));
            }
        }
        info.profile = struct_str(api, st, c"profile").map(|p| p.to_ascii_lowercase());
        info.bit_depth = struct_uint(api, st, c"bit-depth-luma")
            .and_then(|b| u8::try_from(b).ok())
            .filter(|&b| b > 0);
        if let (Some(w), Some(h)) = (
            struct_int(api, st, c"width").and_then(|v| u32::try_from(v).ok()).filter(|&v| v > 0),
            struct_int(api, st, c"height").and_then(|v| u32::try_from(v).ok()).filter(|&v| v > 0),
        ) {
            info.coded_size = Some((w, h));
            info.display_size = match struct_fraction(api, st, c"pixel-aspect-ratio") {
                Some((pn, pd)) => {
                    let dw = (u64::from(w) * u64::from(pn) + u64::from(pd) / 2) / u64::from(pd);
                    u32::try_from(dw).ok().filter(|&v| v > 0).map(|dw| (dw, h)).or(Some((w, h)))
                }
                None => Some((w, h)),
            };
        }
        info.frame_rate =
            struct_fraction(api, st, c"framerate").and_then(|(n, d)| FrameRate::new(n, d));
        if let Some(col) = struct_str(api, st, c"colorimetry") {
            info.color = parse_gst_colorimetry(&col);
        }
        if let Some(md) = struct_str(api, st, c"mastering-display-info") {
            info.hdr.mastering_display = parse_gst_mastering_display(&md);
        }
        if let Some(cll) = struct_str(api, st, c"content-light-level") {
            info.hdr.content_light_level = parse_gst_content_light_level(&cll);
        }
        if let Some(hdr_fmt) = struct_str(api, st, c"hdr-format") {
            info.hdr.hdr10_plus = parse_gst_hdr10_plus(&hdr_fmt);
        }
    });
    if let (Some(orient), Some((dw, dh))) = (tags.orient, info.display_size) {
        info.display_size = Some(upright_size(dw, dh, orient));
    }
    if info.codec.is_none() {
        info.codec = tags.codec;
    }
    (info, tags.orient)
}

/// Sends a `GST_EVENT_SELECT_STREAMS` event containing `stream_ids` to a `playbin3` element.
pub(in crate::video::linux) fn send_select_streams(
    elem: &GstElementRef,
    stream_ids: &[&str],
) -> bool {
    let (Some(append), Some(free_list), Some(new_ev), Some(send_ev)) = (
        elem.api.g_list_append,
        elem.api.g_list_free,
        elem.api.gst_event_new_select_streams,
        elem.api.gst_element_send_event,
    ) else {
        return false;
    };
    let mut cstrings = Vec::with_capacity(stream_ids.len());
    for &id in stream_ids {
        let Ok(cs) = CString::new(id) else { return false };
        cstrings.push(cs);
    }
    let mut list: *mut c_void = ptr::null_mut();
    for cs in &cstrings {
        // SAFETY: `list` is null or a valid `GList*`; `cs` stays alive until `free_list` returns.
        list = unsafe { append(list, cs.as_ptr().cast_mut().cast()) };
    }
    // SAFETY: `gst_event_new_select_streams` borrows `list` and its NUL-terminated UTF-8 strings
    // (transfer-none), returning a transfer-full `GstEvent*`.
    let ev = unsafe { new_ev(list) };
    // SAFETY: frees only the `GList` nodes allocated above; `cstrings` owns the string bytes.
    unsafe { free_list(list) };
    if ev.is_null() {
        return false;
    }
    // SAFETY: `elem.ptr` is a live `GstElement*`; `gst_element_send_event` takes ownership of `ev`.
    unsafe { send_ev(elem.ptr, ev) != 0 }
}

/// Enumerates selectable audio track indices on legacy `playbin` via `n-audio` / `current-audio`.
pub(in crate::video::linux) fn legacy_playbin_tracks(
    elem: &GstElementRef,
) -> (Vec<AudioTrackInfo>, Option<u64>) {
    let Some(n) = elem.get_int_prop(c"n-audio").filter(|&n| n > 0) else {
        return (Vec::new(), None);
    };
    if !elem.has_property(c"current-audio") {
        return (Vec::new(), None);
    }
    let count = (n as usize).min(MAX_AUDIO_TRACKS);
    let tracks = (0..count)
        .map(|i| AudioTrackInfo { id: i as u64, is_default: i == 0, ..AudioTrackInfo::default() })
        .collect();
    let active = elem
        .get_int_prop(c"current-audio")
        .filter(|&cur| cur >= 0 && (cur as usize) < count)
        .map(|cur| cur as u64);
    (tracks, active)
}
