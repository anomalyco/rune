//! GStreamer `GstStreamCollection` audio-track parsing and `select-streams` dispatch.

#![allow(unsafe_code)]

use super::GstElementRef;
use crate::video::audio_track::{AudioTrackInfo, clean_opt, gst_caps_codec};
use crate::video::linux::abi::{
    GST_STREAM_FLAG_SELECT, GST_STREAM_TYPE_AUDIO, GST_STREAM_TYPE_VIDEO, GstApi,
};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;

const MAX_AUDIO_TRACKS: usize = 64;

/// Audio tracks (paired with GStreamer `stream-id`s) and the primary video `stream-id` parsed
/// from a `playbin3` `stream-collection` message.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct GstStreamInfo {
    pub(crate) audio: Vec<(AudioTrackInfo, String)>,
    pub(crate) video_id: Option<String>,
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
        if (stype & GST_STREAM_TYPE_VIDEO) != 0 && info.video_id.is_none() {
            info.video_id = sid.clone();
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
        let (label, language, tag_codec) = stream_tags(api, s);
        let (channels, caps_codec) = stream_caps(api, s);
        let id = info.audio.len() as u64;
        info.audio.push((
            AudioTrackInfo {
                id,
                label,
                language,
                channels,
                codec: caps_codec.or(tag_codec),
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

fn stream_tags(
    api: GstApi,
    stream: *mut c_void,
) -> (Option<String>, Option<String>, Option<String>) {
    let (Some(get_tags), Some(get_str)) = (api.gst_stream_get_tags, api.gst_tag_list_get_string)
    else {
        return (None, None, None);
    };
    // SAFETY: `stream` is a live `GstStream*`; returned `GstTagList*` is transfer-full (or NULL).
    let tags = unsafe { get_tags(stream) };
    if tags.is_null() {
        return (None, None, None);
    }
    let read_tag = |key: &CStr| -> Option<String> {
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
    };
    let label = read_tag(c"title");
    let language = read_tag(c"language-code");
    let codec = read_tag(c"audio-codec");
    // SAFETY: `tags` is an owned `GstTagList*` (`GstMiniObject` subclass).
    unsafe { (api.gst_mini_object_unref)(tags) };
    (label, language, codec)
}

fn stream_caps(api: GstApi, stream: *mut c_void) -> (Option<u32>, Option<String>) {
    let Some(get_caps) = api.gst_stream_get_caps else {
        return (None, None);
    };
    // SAFETY: `stream` is a live `GstStream*`; returned `GstCaps*` is transfer-full (or NULL).
    let caps = unsafe { get_caps(stream) };
    if caps.is_null() {
        return (None, None);
    }
    let mut channels = None;
    let mut codec = None;
    // SAFETY: `caps` is a live `GstCaps*`.
    if unsafe { (api.gst_caps_get_size)(caps) } > 0 {
        // SAFETY: index 0 is within `caps` size; returned `GstStructure*` is borrowed.
        let st = unsafe { (api.gst_caps_get_structure)(caps, 0) };
        if !st.is_null() {
            let mut ch: c_int = 0;
            // SAFETY: `st` is a live `GstStructure*`.
            if unsafe { (api.gst_structure_get_int)(st, c"channels".as_ptr(), &mut ch) } != 0
                && ch > 0
            {
                channels = Some(ch as u32);
            }
            if let Some(get_name) = api.gst_structure_get_name {
                // SAFETY: `st` is a live `GstStructure*`; returned name is borrowed.
                let name_ptr = unsafe { get_name(st) };
                if !name_ptr.is_null() {
                    // SAFETY: `name_ptr` is non-null and NUL-terminated.
                    let name = unsafe { CStr::from_ptr(name_ptr) }.to_string_lossy();
                    let mut mpegver: c_int = 0;
                    // SAFETY: `st` is a live `GstStructure*`.
                    let mv = (unsafe {
                        (api.gst_structure_get_int)(st, c"mpegversion".as_ptr(), &mut mpegver)
                    } != 0)
                        .then_some(mpegver);
                    let mut layer: c_int = 0;
                    // SAFETY: `st` is a live `GstStructure*`.
                    let ly = (unsafe {
                        (api.gst_structure_get_int)(st, c"layer".as_ptr(), &mut layer)
                    } != 0)
                        .then_some(layer);
                    codec = gst_caps_codec(&name, mv, ly);
                }
            }
        }
    }
    // SAFETY: `caps` is an owned `GstCaps*` (`GstMiniObject` subclass).
    unsafe { (api.gst_mini_object_unref)(caps) };
    (channels, codec)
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
