//! Safe RAII wrappers over runtime-loaded GStreamer 1.0 elements, buses, caps, and samples.
//!
//! Every owned GObject (`GstElement`, `GstBus`) and `GstMiniObject` (`GstCaps`, `GstSample`,
//! `GstMessage`) releases its reference on `Drop`, and signal closures use GLib's `GClosureNotify`
//! so callback userdata is neither leaked nor freed early.

#![allow(unsafe_code)]

mod appsrc;
mod audio_tracks;
mod dmabuf;
mod element;
mod paired;
mod restrict;

pub(crate) use audio_tracks::GstStreamInfo;
pub(in crate::video::linux) use audio_tracks::{legacy_playbin_tracks, send_select_streams};
#[cfg(test)]
mod seek_pts_tests;

pub(crate) use element::GstElementRef;

use super::abi::{
    GError, GST_MAP_READ, GST_MESSAGE_ASYNC_DONE, GST_MESSAGE_BUFFERING,
    GST_MESSAGE_DURATION_CHANGED,
    GST_MESSAGE_ELEMENT, GST_MESSAGE_EOS, GST_MESSAGE_ERROR, GST_MESSAGE_TAG, GstApi,
    GstBuffer, GstMapInfo, GstMessage, take_gerror,
};
use super::caps::{
    DmabufFallbackAction, DrmFormatCaps, GstPixelFormat, NegotiatedCaps, PlaneLayout,
    classify_dmabuf_fallback, default_plane_layouts, parse_colorimetry, parse_drm_format_caps,
    parse_framerate, unpack_video_frame, unpack_video_frame_pooled,
};
use super::lifecycle::DmabufLifecycle;
use crate::frame::plane_pool::{PlaneBufferPool, PooledByteFrame};
use super::diagnostics::{format_gst_error_with_missing, record_missing_plugin};
use super::state::{DecodedFrame, gst_ns_to_secs, is_gst_not_negotiated};
use crate::native_surface::{ByteFrame, MappedByteFrame, MappedBytes, Orient};
use std::cell::RefCell;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;
use std::sync::Arc;

/// High-level bus event parsed from a popped `GstMessage`.
#[derive(Debug)]
pub(crate) enum BusEvent {
    Eos,
    Error { message: String, not_negotiated: bool },
    AsyncDone,
    Buffering { percent: i32 },
    DurationChanged,
    StreamCollection { has_audio: bool, streams: GstStreamInfo },
    ImageOrientation(Orient),
    Other,
}

/// Owned reference to a `GstBus`.
pub(crate) struct GstBusRef {
    api: GstApi,
    ptr: *mut c_void,
    missing_plugins: RefCell<Vec<String>>,
}

// SAFETY: `GstBus` is thread-safe and refcounted; each bus handle lives on one worker thread.
unsafe impl Send for GstBusRef {}

impl Drop for GstBusRef {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` is an owned `GstBus*` returned by `gst_element_get_bus`.
            unsafe { (self.api.gst_object_unref)(self.ptr) };
            self.ptr = ptr::null_mut();
        }
    }
}

impl GstBusRef {
    pub(crate) fn set_flushing(&self, flushing: bool) {
        if let Some(set_flushing) = self.api.gst_bus_set_flushing {
            // SAFETY: `self.ptr` is a live `GstBus*`.
            unsafe { set_flushing(self.ptr, c_int::from(flushing)) };
        }
    }

    pub(crate) fn pop(&self) -> Option<BusEvent> {
        // SAFETY: `self.ptr` is a live `GstBus*`; returned message (if non-null) is transfer-full.
        let msg = unsafe { (self.api.gst_bus_pop)(self.ptr) };
        (!msg.is_null()).then(|| self.parse_and_unref(msg))
    }

    pub(super) fn timed_pop(&self, timeout_ns: u64) -> Option<BusEvent> {
        // SAFETY: `self.ptr` is a live `GstBus*`; returned message (if non-null) is transfer-full.
        let msg = unsafe { (self.api.gst_bus_timed_pop)(self.ptr, timeout_ns) };
        (!msg.is_null()).then(|| self.parse_and_unref(msg))
    }

    fn parse_and_unref(&self, msg: *mut c_void) -> BusEvent {
        struct MsgGuard {
            api: GstApi,
            ptr: *mut c_void,
        }
        impl Drop for MsgGuard {
            fn drop(&mut self) {
                // SAFETY: `self.ptr` is an owned `GstMessage*` (`GstMiniObject` subclass).
                unsafe { (self.api.gst_mini_object_unref)(self.ptr) };
            }
        }
        let _guard = MsgGuard { api: self.api, ptr: msg };

        // SAFETY: `msg` is a non-null `GstMessage*` matching GStreamer 1.0's public struct layout.
        let msg_type = unsafe { (*msg.cast::<GstMessage>()).msg_type };
        match msg_type {
            GST_MESSAGE_EOS => BusEvent::Eos,
            GST_MESSAGE_ASYNC_DONE => BusEvent::AsyncDone,
            GST_MESSAGE_BUFFERING => {
                if let Some(parse) = self.api.gst_message_parse_buffering {
                    let mut percent: c_int = 100;
                    // SAFETY: `msg` is a `GST_MESSAGE_BUFFERING` message and `percent` is a valid
                    // writable `gint` (`c_int`) out-parameter.
                    unsafe { parse(msg, &mut percent) };
                    BusEvent::Buffering { percent }
                } else {
                    BusEvent::Other
                }
            }
            GST_MESSAGE_DURATION_CHANGED => BusEvent::DurationChanged,
            GST_MESSAGE_TAG => self.parse_tag_orientation(msg),
            GST_MESSAGE_ERROR => {
                let mut gerr: *mut GError = ptr::null_mut();
                let mut debug: *mut c_char = ptr::null_mut();
                // SAFETY: `msg` is a `GST_MESSAGE_ERROR` message; `gerr` and `debug` are freed
                // immediately after copying their text.
                unsafe { (self.api.gst_message_parse_error)(msg, &mut gerr, &mut debug) };
                let message = take_gerror(self.api, gerr);
                let debug_str = if debug.is_null() {
                    None
                } else {
                    // SAFETY: `debug` is a GLib-allocated NUL-terminated string, freed via `g_free`.
                    let s = unsafe { CStr::from_ptr(debug) }.to_string_lossy().into_owned();
                    // SAFETY: `debug` came from `gst_message_parse_error` and is freed once.
                    unsafe { (self.api.g_free)(debug.cast::<c_void>()) };
                    Some(s)
                };
                let not_negotiated = is_gst_not_negotiated(&message, debug_str.as_deref());
                let missing = self.missing_plugins.borrow();
                BusEvent::Error {
                    message: format_gst_error_with_missing(
                        &message,
                        debug_str.as_deref(),
                        &missing,
                    ),
                    not_negotiated,
                }
            }
            GST_MESSAGE_ELEMENT => {
                self.note_missing_plugin(msg);
                BusEvent::Other
            }
            other => self.parse_extended(msg, other),
        }
    }

    fn parse_tag_orientation(&self, msg: *mut c_void) -> BusEvent {
        let Some(parse_tag) = self.api.gst_message_parse_tag else {
            return BusEvent::Other;
        };
        let mut tags: *mut c_void = ptr::null_mut();
        // SAFETY: `msg` is a `GST_MESSAGE_TAG` message; `tags` is transfer-full (or NULL).
        unsafe { parse_tag(msg, &mut tags) };
        if tags.is_null() {
            return BusEvent::Other;
        }
        // SAFETY: `tags` is a live, non-null `GstTagList*`.
        let orient = unsafe { audio_tracks::tag_list_image_orientation(self.api, tags) };
        // SAFETY: `tags` is an owned `GstTagList*` (`GstMiniObject` subclass).
        unsafe { (self.api.gst_mini_object_unref)(tags) };
        orient.map_or(BusEvent::Other, BusEvent::ImageOrientation)
    }

    fn note_missing_plugin(&self, msg: *mut c_void) {
        let (Some(get_structure), Some(get_name)) =
            (self.api.gst_message_get_structure, self.api.gst_structure_get_name)
        else {
            return;
        };
        // SAFETY: `msg` is a live `GstMessage*`; the returned `GstStructure*` is borrowed from it.
        let st = unsafe { get_structure(msg) };
        if st.is_null() {
            return;
        }
        // SAFETY: `st` is a non-null `GstStructure*`; returned name is interned (transfer-none).
        let st_name = unsafe { get_name(st) };
        // SAFETY: `st_name` is checked non-null before reading.
        if st_name.is_null() || unsafe { CStr::from_ptr(st_name) }.to_bytes() != b"missing-plugin" {
            return;
        }
        let field = |key: &CStr| {
            // SAFETY: `st` is a live `GstStructure*`; `gst_structure_get_string` returns NULL when
            // the field is absent or not a string, and otherwise a borrowed NUL-terminated string.
            let p = unsafe { (self.api.gst_structure_get_string)(st, key.as_ptr()) };
            (!p.is_null()).then(|| {
                // SAFETY: `p` is non-null and valid for the lifetime of `msg`.
                unsafe { CStr::from_ptr(p) }.to_string_lossy()
            })
        };
        let name = field(c"name");
        let detail = field(c"detail");
        let kind = field(c"type");
        record_missing_plugin(
            &mut self.missing_plugins.borrow_mut(),
            name.as_deref(),
            detail.as_deref(),
            kind.as_deref(),
        );
    }

    fn parse_extended(&self, msg: *mut c_void, msg_type: c_int) -> BusEvent {
        let (Some(type_name_fn), Some(parse_coll), Some(coll_size), Some(coll_stream), Some(stream_type)) = (
            self.api.gst_message_type_get_name,
            self.api.gst_message_parse_stream_collection,
            self.api.gst_stream_collection_get_size,
            self.api.gst_stream_collection_get_stream,
            self.api.gst_stream_get_stream_type,
        ) else {
            return BusEvent::Other;
        };
        // SAFETY: `gst_message_type_get_name` returns a static NUL-terminated string or NULL.
        let name_ptr = unsafe { type_name_fn(msg_type) };
        // SAFETY: `name_ptr` is checked non-null before reading.
        let is_coll = !name_ptr.is_null()
            && unsafe { CStr::from_ptr(name_ptr) }.to_bytes() == b"stream-collection";
        if !is_coll {
            return BusEvent::Other;
        }
        let mut coll: *mut c_void = ptr::null_mut();
        // SAFETY: `msg` is a `stream-collection` message; `coll` is transfer-full.
        unsafe { parse_coll(msg, &mut coll) };
        if coll.is_null() {
            return BusEvent::Other;
        }
        let _ = (coll_size, coll_stream, stream_type);
        // SAFETY: `coll` is a live, non-null `GstStreamCollection*` and the three collection
        // function pointers were verified `Some` above.
        let (has_audio, streams) = unsafe { audio_tracks::parse_stream_collection(self.api, coll) };
        // SAFETY: `coll` is transfer-full from `gst_message_parse_stream_collection`.
        unsafe { (self.api.gst_object_unref)(coll) };
        BusEvent::StreamCollection { has_audio, streams }
    }
}

/// Owned reference to a `GstCaps`.
pub(crate) struct GstCapsRef {
    api: GstApi,
    ptr: *mut c_void,
}

impl Drop for GstCapsRef {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` is an owned `GstCaps*` (`GstMiniObject` subclass).
            unsafe { (self.api.gst_mini_object_unref)(self.ptr) };
            self.ptr = ptr::null_mut();
        }
    }
}

impl GstCapsRef {
    pub(crate) fn from_str(api: GstApi, caps: &CStr) -> Result<Self, String> {
        // SAFETY: `caps` is NUL-terminated; returned pointer (if non-null) is owned.
        let ptr = unsafe { (api.gst_caps_from_string)(caps.as_ptr()) };
        if ptr.is_null() {
            return Err(format!("invalid GStreamer caps: {}", caps.to_string_lossy()));
        }
        Ok(Self { api, ptr })
    }
}

/// Owned reference to a `GstSample` pulled from `appsink`.
pub(crate) struct GstSampleRef {
    api: GstApi,
    ptr: *mut c_void,
}

// SAFETY: `GstSample` is a `GstMiniObject` with atomic reference counting; unreffing it from
// another thread (such as Rune's dmabuf read-completion callback) safely returns its `GstBuffer`
// to the upstream `GstBufferPool`.
unsafe impl Send for GstSampleRef {}

impl Drop for GstSampleRef {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` is an owned `GstSample*` (`GstMiniObject` subclass).
            unsafe { (self.api.gst_mini_object_unref)(self.ptr) };
            self.ptr = ptr::null_mut();
        }
    }
}

/// Result of unpacking a live `appsink` `GstSampleRef`.
pub(crate) enum SampleUnpack {
    /// Successfully unpacked a zero-copy `Dmabuf` or CPU `ByteFrame`.
    Frame { frame: DecodedFrame, caps: NegotiatedCaps, pts: Option<f64> },
    /// The sample carried invalid/unsupported `DMA_DRM` caps or a non-linear (tiled/compressed)
    /// dmabuf whose extraction failed. The caller must downgrade `appsink` to system-memory
    /// `VIDEO_APPSINK_CAPS`, trigger upstream `GST_EVENT_RECONFIGURE`, and skip this frame without
    /// failing playback.
    DowngradeDmabufAndSkip,
}

enum ParsedSampleCaps {
    Ready {
        caps: NegotiatedCaps,
        drm: Option<DrmFormatCaps>,
        has_dmabuf: bool,
        format_name: String,
    },
    DowngradeDmabufAndSkip,
}

/// Tolerance matching a clipped GStreamer buffer's `pts` to the requested accurate-seek target,
/// covering nanosecond and container-timescale rounding.
const SEEK_CLIP_MATCH_TOLERANCE_SECS: f64 = 1e-3;

/// Recovers a constant-frame-rate video frame's unclipped start timestamp after a GStreamer
/// `GST_SEEK_FLAG_ACCURATE` seek.
///
/// GStreamer clips the first buffer crossing the seek segment start so `pts` advances to the seek
/// target and `duration` shrinks to preserve the frame's true end (`pts + duration`). When a
/// buffer matches `seek_target` and has a strictly shorter positive duration than the negotiated
/// nominal `frame_duration`, the frame's own start is `(pts + duration) - frame_duration`, clamped
/// to `>= 0.0`. Variable-frame-rate streams (`frame_duration == None`), unclipped buffers, and
/// buffers away from `seek_target` are returned unchanged.
pub(super) fn unclip_seek_pts(
    pts: Option<f64>,
    duration: Option<f64>,
    frame_duration: Option<f64>,
    seek_target: Option<f64>,
) -> Option<f64> {
    let pts = pts?;
    let (Some(dur), Some(step), Some(target)) = (duration, frame_duration, seek_target) else {
        return Some(pts);
    };
    if !pts.is_finite() || !dur.is_finite() || !step.is_finite() || !target.is_finite() {
        return Some(pts);
    }
    if dur <= 0.0 || step <= 0.0 || dur >= step - 1e-6 {
        return Some(pts);
    }
    if (pts - target).abs() > SEEK_CLIP_MATCH_TOLERANCE_SECS {
        return Some(pts);
    }
    Some(((pts + dur) - step).max(0.0))
}

impl GstSampleRef {
    /// Extracts the decoded video frame as a zero-copy `Dmabuf` when the sample carries valid
    /// dmabuf planes matching `allowed_formats`, retaining `self` inside `Dmabuf::on_read` via
    /// `lifecycle` so GPU read timeouts/shutdowns quarantine the sample until `GST_STATE_NULL` and
    /// deferred Vulkan import failures trigger seamless system-memory downgrade.
    ///
    /// Never maps tiled/compressed dmabufs linearly on CPU and never fails fatally on invalid or
    /// unsupported `DMA_DRM` caps: both return [`SampleUnpack::DowngradeDmabufAndSkip`].
    pub(crate) fn unpack_frame(
        self,
        allowed_formats: &[(u32, u64)],
        lifecycle: &Arc<DmabufLifecycle<Self>>,
        plane_pool: &PlaneBufferPool,
        seek_target: Option<f64>,
    ) -> Result<SampleUnpack, String> {
        let (caps_ptr, buf_ptr) = self.caps_and_buffer()?;
        let ParsedSampleCaps::Ready { caps, drm, has_dmabuf, format_name } =
            parse_caps(self.api, caps_ptr)?
        else {
            return Ok(SampleUnpack::DowngradeDmabufAndSkip);
        };
        // SAFETY: `buf_ptr` is a live `GstBuffer*` matching GStreamer 1.0's public struct layout.
        let (raw_pts, raw_dur) = unsafe {
            let buf = &*buf_ptr.cast::<GstBuffer>();
            (buf.pts, buf.duration)
        };
        let pts = unclip_seek_pts(gst_ns_to_secs(raw_pts), gst_ns_to_secs(raw_dur), caps.frame_duration, seek_target);

        if let Some(drm) = drm
            && !allowed_formats.is_empty()
            && let Some(dmabuf) =
                dmabuf::try_extract_dmabuf(self.api, buf_ptr, &caps, drm, allowed_formats)
        {
            plane_pool.on_external_frame();
            let lc = Arc::clone(lifecycle);
            let dmabuf = dmabuf.on_read(move |result| lc.handle_read_result(self, &result));
            return Ok(SampleUnpack::Frame { frame: DecodedFrame::Dmabuf(dmabuf), caps, pts });
        }

        if classify_dmabuf_fallback(has_dmabuf, &format_name, drm)
            == DmabufFallbackAction::DowngradeAndSkip
        {
            return Ok(SampleUnpack::DowngradeDmabufAndSkip);
        }

        let frame = if !has_dmabuf {
            unpack_sample_zero_copy_or_pooled(self, buf_ptr, &caps, plane_pool)?
        } else {
            DecodedFrame::PooledBytes(unpack_mapped_bytes_pooled(self.api, buf_ptr, &caps, plane_pool)?)
        };
        Ok(SampleUnpack::Frame { frame, caps, pts })
    }

    /// Extracts the decoded video frame into CPU system memory (`ByteFrame`), used by headless
    /// `StillDecoder`.
    pub(super) fn unpack(&self, seek_target: Option<f64>) -> Result<(ByteFrame, NegotiatedCaps, Option<f64>), String> {
        let (caps_ptr, buf_ptr) = self.caps_and_buffer()?;
        let ParsedSampleCaps::Ready { caps, .. } = parse_caps(self.api, caps_ptr)? else {
            return Err("unexpected DMA_DRM caps on headless CPU decoder".into());
        };
        // SAFETY: `buf_ptr` is a live `GstBuffer*` matching GStreamer 1.0's public struct layout.
        let (raw_pts, raw_dur) = unsafe {
            let buf = &*buf_ptr.cast::<GstBuffer>();
            (buf.pts, buf.duration)
        };
        let pts = unclip_seek_pts(gst_ns_to_secs(raw_pts), gst_ns_to_secs(raw_dur), caps.frame_duration, seek_target);
        let frame = unpack_mapped_bytes(self.api, buf_ptr, &caps)?;
        Ok((frame, caps, pts))
    }

    fn caps_and_buffer(&self) -> Result<(*const c_void, *mut c_void), String> {
        // SAFETY: `self.ptr` is a live `GstSample*`; caps and buffer are borrowed (transfer-none).
        let (caps_ptr, buf_ptr) = unsafe {
            (
                (self.api.gst_sample_get_caps)(self.ptr),
                (self.api.gst_sample_get_buffer)(self.ptr),
            )
        };
        if caps_ptr.is_null() {
            return Err("GStreamer video sample has no caps".into());
        }
        if buf_ptr.is_null() {
            return Err("GStreamer video sample has no buffer".into());
        }
        Ok((caps_ptr.cast_const(), buf_ptr))
    }
}

fn with_mapped_bytes<T>(
    api: GstApi,
    buf_ptr: *mut c_void,
    caps: &NegotiatedCaps,
    f: impl FnOnce(&[u8], &[PlaneLayout]) -> Result<T, String>,
) -> Result<T, String> {
    let mut map_info = GstMapInfo::zeroed();
    // SAFETY: `buf_ptr` is a live `GstBuffer*` and `map_info` is zero-initialized.
    if unsafe { (api.gst_buffer_map)(buf_ptr, &mut map_info, GST_MAP_READ) } == 0 {
        return Err("failed to map GStreamer video buffer for reading".into());
    }

    struct UnmapGuard {
        api: GstApi,
        buf: *mut c_void,
        info: GstMapInfo,
    }
    impl Drop for UnmapGuard {
        fn drop(&mut self) {
            // SAFETY: `self.buf` was successfully mapped into `self.info` above.
            unsafe { (self.api.gst_buffer_unmap)(self.buf, &mut self.info) };
        }
    }
    let guard = UnmapGuard { api, buf: buf_ptr, info: map_info };

    if guard.info.data.is_null() || guard.info.size == 0 {
        return Err("mapped GStreamer video buffer is empty".into());
    }
    // SAFETY: `gst_buffer_map` guarantees `data` is valid for `size` readable bytes until
    // `guard` drops.
    let data = unsafe { std::slice::from_raw_parts(guard.info.data, guard.info.size) };
    let (planes, n_planes) = read_plane_layouts(api, buf_ptr, caps, data.len())?;
    f(data, &planes[..n_planes])
}

/// Read-mapped `GstBuffer` paired with its owning [`GstSampleRef`] so `NativeSurface` can upload
/// plane rows directly into GPU staging memory without an intermediate CPU copy on the worker.
///
/// `Drop` unmaps `buf` before `_sample` drops and returns the buffer to its upstream
/// `GstBufferPool`.
struct MappedGstSample {
    api: GstApi,
    buf: *mut c_void,
    info: GstMapInfo,
    _sample: GstSampleRef,
}

// SAFETY: `GstSample` and `GstBuffer` are atomically refcounted `GstMiniObject`s, and
// `gst_buffer_unmap` / `gst_mini_object_unref` are safe to call from any thread.
unsafe impl Send for MappedGstSample {}

// SAFETY: `GST_MAP_READ` locks the underlying `GstMemory` read-only for the lifetime of the map,
// so `info.data..info.data + info.size` is immutable until `Drop` calls `gst_buffer_unmap`.
unsafe impl Sync for MappedGstSample {}

impl Drop for MappedGstSample {
    fn drop(&mut self) {
        // SAFETY: `self.buf` was mapped into `self.info` via `gst_buffer_map` and remains alive
        // because `self._sample` is dropped after `Drop::drop` returns.
        unsafe { (self.api.gst_buffer_unmap)(self.buf, &mut self.info) };
    }
}

impl MappedBytes for MappedGstSample {
    fn as_bytes(&self) -> &[u8] {
        // SAFETY: `info.data` is verified non-null and valid for `info.size` immutable bytes until
        // `self` drops and unmaps `self.buf`.
        unsafe { std::slice::from_raw_parts(self.info.data, self.info.size) }
    }
}

fn unpack_sample_zero_copy_or_pooled(
    sample: GstSampleRef,
    buf_ptr: *mut c_void,
    caps: &NegotiatedCaps,
    pool: &PlaneBufferPool,
) -> Result<DecodedFrame, String> {
    let api = sample.api;
    let mut map_info = GstMapInfo::zeroed();
    // SAFETY: `buf_ptr` is a live `GstBuffer*` owned by `sample` and `map_info` is zeroed.
    if unsafe { (api.gst_buffer_map)(buf_ptr, &mut map_info, GST_MAP_READ) } == 0 {
        return Err("failed to map GStreamer video buffer for reading".into());
    }
    let mapped = MappedGstSample { api, buf: buf_ptr, info: map_info, _sample: sample };
    if mapped.info.data.is_null() || mapped.info.size == 0 {
        return Err("mapped GStreamer video buffer is empty".into());
    }
    let (planes, n_planes) = read_plane_layouts(api, buf_ptr, caps, mapped.info.size)?;
    if let Some((format, mapped_planes)) =
        super::mapped::mapped_frame_spec(caps, mapped.info.size, &planes[..n_planes])?
    {
        let frame = MappedByteFrame::new(
            caps.width,
            caps.height,
            format,
            caps.color,
            mapped_planes,
            Arc::new(mapped),
        )?;
        pool.on_external_frame();
        return Ok(DecodedFrame::MappedBytes(frame));
    }
    let pooled = unpack_video_frame_pooled(caps, mapped.as_bytes(), &planes[..n_planes], pool)?;
    Ok(DecodedFrame::PooledBytes(pooled))
}

fn unpack_mapped_bytes(
    api: GstApi,
    buf_ptr: *mut c_void,
    caps: &NegotiatedCaps,
) -> Result<ByteFrame, String> {
    with_mapped_bytes(api, buf_ptr, caps, |data, planes| unpack_video_frame(caps, data, planes))
}

fn unpack_mapped_bytes_pooled(
    api: GstApi,
    buf_ptr: *mut c_void,
    caps: &NegotiatedCaps,
    pool: &PlaneBufferPool,
) -> Result<PooledByteFrame, String> {
    with_mapped_bytes(api, buf_ptr, caps, |data, planes| {
        unpack_video_frame_pooled(caps, data, planes, pool)
    })
}

fn caps_has_dmabuf_feature(api: GstApi, caps_ptr: *const c_void) -> bool {
    let (Some(get_features), Some(contains)) =
        (api.gst_caps_get_features, api.gst_caps_features_contains)
    else {
        return false;
    };
    // SAFETY: `caps_ptr` is a live `GstCaps*` with size > 0; returned pointer is borrowed.
    let features = unsafe { get_features(caps_ptr, 0) };
    if features.is_null() {
        return false;
    }
    // SAFETY: `features` is non-null and feature name is NUL-terminated.
    unsafe { contains(features, c"memory:DMABuf".as_ptr()) != 0 }
}

fn parse_caps(api: GstApi, caps_ptr: *const c_void) -> Result<ParsedSampleCaps, String> {
    // SAFETY: `caps_ptr` is a live `GstCaps*`.
    if unsafe { (api.gst_caps_get_size)(caps_ptr) } == 0 {
        return Err("GStreamer video caps are empty".into());
    }
    // SAFETY: `0 < size`; returned `GstStructure*` is borrowed from `caps_ptr`.
    let st = unsafe { (api.gst_caps_get_structure)(caps_ptr, 0) };
    if st.is_null() {
        return Err("GStreamer video caps missing structure 0".into());
    }
    let (mut w, mut h): (c_int, c_int) = (0, 0);
    // SAFETY: `st` is a live `GstStructure*` and field names are NUL-terminated.
    let (has_w, has_h) = unsafe {
        (
            (api.gst_structure_get_int)(st, c"width".as_ptr(), &mut w) != 0,
            (api.gst_structure_get_int)(st, c"height".as_ptr(), &mut h) != 0,
        )
    };
    if !has_w || !has_h || w <= 0 || h <= 0 {
        return Err("GStreamer video caps missing valid width/height".into());
    }
    // SAFETY: `st` is a live `GstStructure*`; returned format pointer is borrowed if non-null.
    let fmt_ptr = unsafe { (api.gst_structure_get_string)(st, c"format".as_ptr()) };
    if fmt_ptr.is_null() {
        return Err("GStreamer video caps missing pixel format".into());
    }
    // SAFETY: `fmt_ptr` is non-null and NUL-terminated.
    let fmt_name = unsafe { CStr::from_ptr(fmt_ptr) }.to_string_lossy().into_owned();

    let has_dmabuf = caps_has_dmabuf_feature(api, caps_ptr);
    // SAFETY: `st` is a live `GstStructure*`; returned `drm-format` string is borrowed if non-null.
    let drm_ptr = unsafe { (api.gst_structure_get_string)(st, c"drm-format".as_ptr()) };
    let drm_name = if drm_ptr.is_null() {
        None
    } else {
        // SAFETY: `drm_ptr` is non-null and NUL-terminated.
        Some(unsafe { CStr::from_ptr(drm_ptr) }.to_string_lossy())
    };
    let drm = if has_dmabuf { parse_drm_format_caps(&fmt_name, drm_name.as_deref()) } else { None };
    if has_dmabuf && fmt_name.trim() == "DMA_DRM" && drm.is_none() {
        // Invalid modifier (e.g. `DRM_FORMAT_MOD_INVALID`) or unsupported DRM fourcc: downgrade
        // `appsink` to system-memory caps cleanly instead of failing the player fatally.
        return Ok(ParsedSampleCaps::DowngradeDmabufAndSkip);
    }
    let format = match drm {
        Some(d) => match GstPixelFormat::from_drm_fourcc(d.fourcc) {
            Some(fmt) => fmt,
            None => return Ok(ParsedSampleCaps::DowngradeDmabufAndSkip),
        },
        None => GstPixelFormat::parse(&fmt_name)
            .ok_or_else(|| format!("unsupported GStreamer video format '{fmt_name}'"))?,
    };

    let (mut fps_num, mut fps_den): (c_int, c_int) = (0, 1);
    // SAFETY: `st` is a live `GstStructure*`.
    let has_fps = unsafe {
        (api.gst_structure_get_fraction)(st, c"framerate".as_ptr(), &mut fps_num, &mut fps_den) != 0
    };
    let frame_duration = if has_fps { parse_framerate(fps_num, fps_den) } else { None };

    // SAFETY: `st` is a live `GstStructure*`; returned colorimetry string is borrowed if non-null.
    let col_ptr = unsafe { (api.gst_structure_get_string)(st, c"colorimetry".as_ptr()) };
    let colorimetry = if col_ptr.is_null() {
        None
    } else {
        // SAFETY: `col_ptr` is non-null and NUL-terminated.
        Some(unsafe { CStr::from_ptr(col_ptr) }.to_string_lossy())
    };
    let (full_range, color) = parse_colorimetry(colorimetry.as_deref(), format);

    Ok(ParsedSampleCaps::Ready {
        caps: NegotiatedCaps {
            width: w as u32,
            height: h as u32,
            format,
            full_range,
            color,
            frame_duration,
        },
        drm,
        has_dmabuf,
        format_name: fmt_name,
    })
}

fn read_plane_layouts(
    api: GstApi,
    buf_ptr: *mut c_void,
    caps: &NegotiatedCaps,
    buf_len: usize,
) -> Result<([PlaneLayout; 2], usize), String> {
    let meta = dmabuf::buffer_get_video_meta(api, buf_ptr);
    if meta.is_null() {
        return default_plane_layouts(caps, buf_len);
    }
    // SAFETY: `meta` is a non-null `GstVideoMeta*` borrowed from `buf_ptr`.
    let (n_planes, offsets, strides) =
        unsafe { ((*meta).n_planes as usize, (*meta).offset, (*meta).stride) };
    let expected = match caps.format {
        GstPixelFormat::Nv12 | GstPixelFormat::P010 => 2,
        GstPixelFormat::Bgra
        | GstPixelFormat::Bgrx
        | GstPixelFormat::Rgba
        | GstPixelFormat::Rgbx => 1,
    };
    if n_planes < expected {
        return default_plane_layouts(caps, buf_len);
    }
    let mut out = [PlaneLayout::default(); 2];
    for (dst, (&offset, &stride)) in out.iter_mut().zip(offsets.iter().zip(strides.iter())).take(expected) {
        if stride < 0 {
            return Err("negative GStreamer video plane stride is not supported".into());
        }
        *dst = PlaneLayout { offset, stride: stride as usize };
    }
    Ok((out, expected))
}
