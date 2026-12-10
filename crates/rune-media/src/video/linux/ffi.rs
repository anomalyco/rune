//! Safe RAII wrappers over runtime-loaded GStreamer 1.0 elements, buses, caps, and samples.
//!
//! Every owned GObject (`GstElement`, `GstBus`) and `GstMiniObject` (`GstCaps`, `GstSample`,
//! `GstMessage`) releases its reference on `Drop`, and signal closures use GLib's `GClosureNotify`
//! so callback userdata is neither leaked nor freed early.

#![allow(unsafe_code)]

use super::super::MediaStream;
use super::abi::{
    G_TYPE_BOOLEAN, G_TYPE_DOUBLE, G_TYPE_INT, G_TYPE_STRING, GError, GST_APP_STREAM_TYPE_RANDOM_ACCESS,
    GST_FORMAT_TIME, GST_MAP_READ, GST_MESSAGE_ASYNC_DONE, GST_MESSAGE_DURATION_CHANGED,
    GST_MESSAGE_EOS, GST_MESSAGE_ERROR, GST_SEEK_FLAG_ACCURATE, GST_SEEK_FLAG_FLUSH,
    GST_SEEK_FLAG_KEY_UNIT, GST_SEEK_TYPE_NONE, GST_SEEK_TYPE_SET, GST_STREAM_TYPE_AUDIO, GValue,
    GstApi, GstBuffer, GstMapInfo, GstMessage, GstState, GstStateChange, GstVideoMeta,
    has_property, take_gerror,
};
use super::caps::{
    GstPixelFormat, NegotiatedCaps, PlaneLayout, default_plane_layouts, parse_colorimetry,
    parse_framerate, unpack_video_frame,
};
use super::state::{format_gst_error, format_missing_element_error, gst_ns_to_secs};
use crate::native_surface::ByteFrame;
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

// Chunk bounds for `appsrc` reads.
const APPSRC_DEFAULT_CHUNK: usize = 64 * 1024;
const APPSRC_MAX_CHUNK: usize = 256 * 1024;

/// High-level bus event parsed from a popped `GstMessage`.
#[derive(Debug)]
pub(super) enum BusEvent {
    Eos,
    Error(String),
    AsyncDone,
    DurationChanged,
    StreamCollection { has_audio: bool },
    Other,
}

/// Owned, sunk reference to a `GstElement` (always released with `gst_object_unref` on `Drop`).
pub(super) struct GstElementRef {
    api: GstApi,
    ptr: *mut c_void,
}

// SAFETY: GStreamer elements are internally thread-safe refcounted GObjects; each `GstElementRef`
// is exclusively driven by a single worker or headless thread at a time.
unsafe impl Send for GstElementRef {}

impl Drop for GstElementRef {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` is an owned, sunk `GstElement*` reference.
            unsafe { (self.api.gst_object_unref)(self.ptr) };
            self.ptr = ptr::null_mut();
        }
    }
}

impl GstElementRef {
    /// Creates an element by factory name and immediately sinks its floating reference.
    pub(super) fn make(api: GstApi, factory: &CStr) -> Result<Self, String> {
        // SAFETY: `factory` is NUL-terminated; `name` NULL asks GStreamer to pick a unique name.
        let raw = unsafe { (api.gst_element_factory_make)(factory.as_ptr(), ptr::null()) };
        if raw.is_null() {
            return Err(format_missing_element_error(&factory.to_string_lossy()));
        }
        // SAFETY: `raw` is a freshly created `GstElement` with a floating reference; sinking it
        // transfers a single strong reference to `GstElementRef`.
        let sunk = unsafe { (api.gst_object_ref_sink)(raw) };
        Ok(Self { api, ptr: sunk })
    }

    pub(super) fn set_state(&self, state: GstState) -> GstStateChange {
        // SAFETY: `self.ptr` is a live `GstElement*`.
        let ret = unsafe { (self.api.gst_element_set_state)(self.ptr, state as c_int) };
        GstStateChange::from_raw(ret)
    }

    pub(super) fn set_null(&self) {
        let _state = self.set_state(GstState::Null);
    }

    pub(super) fn set_bool_prop(&self, name: &CStr, value: bool) {
        let mut gval = GValue::zeroed();
        // SAFETY: `gval` is initialized as `G_TYPE_BOOLEAN` and unset after `g_object_set_property`.
        unsafe {
            (self.api.g_value_init)(&mut gval, G_TYPE_BOOLEAN);
            (self.api.g_value_set_boolean)(&mut gval, c_int::from(value));
            (self.api.g_object_set_property)(self.ptr, name.as_ptr(), &gval);
            (self.api.g_value_unset)(&mut gval);
        }
    }

    pub(super) fn set_double_prop(&self, name: &CStr, value: f64) {
        let mut gval = GValue::zeroed();
        // SAFETY: `gval` is initialized as `G_TYPE_DOUBLE` and unset after `g_object_set_property`.
        unsafe {
            (self.api.g_value_init)(&mut gval, G_TYPE_DOUBLE);
            (self.api.g_value_set_double)(&mut gval, value);
            (self.api.g_object_set_property)(self.ptr, name.as_ptr(), &gval);
            (self.api.g_value_unset)(&mut gval);
        }
    }

    pub(super) fn set_string_prop(&self, name: &CStr, value: &CStr) {
        let mut gval = GValue::zeroed();
        // SAFETY: `gval` is initialized as `G_TYPE_STRING`, copies `value`, and is unset afterward.
        unsafe {
            (self.api.g_value_init)(&mut gval, G_TYPE_STRING);
            (self.api.g_value_set_string)(&mut gval, value.as_ptr());
            (self.api.g_object_set_property)(self.ptr, name.as_ptr(), &gval);
            (self.api.g_value_unset)(&mut gval);
        }
    }

    pub(super) fn set_element_prop(&self, name: &CStr, child: &GstElementRef) {
        let mut gval = GValue::zeroed();
        // SAFETY: `gst_element_get_type` returns `GST_TYPE_ELEMENT`; `g_value_set_object` refs
        // `child.ptr`, `g_object_set_property` assigns it, and `g_value_unset` releases `gval`.
        unsafe {
            let elem_type = (self.api.gst_element_get_type)();
            (self.api.g_value_init)(&mut gval, elem_type);
            (self.api.g_value_set_object)(&mut gval, child.ptr);
            (self.api.g_object_set_property)(self.ptr, name.as_ptr(), &gval);
            (self.api.g_value_unset)(&mut gval);
        }
    }

    pub(super) fn set_arg(&self, name: &CStr, value: &CStr) {
        // SAFETY: `self.ptr` is a live `GstElement*` and both strings are NUL-terminated.
        unsafe { (self.api.gst_util_set_object_arg)(self.ptr, name.as_ptr(), value.as_ptr()) };
    }

    pub(super) fn get_int_prop(&self, name: &CStr) -> Option<i32> {
        if !has_property(self.api, self.ptr, name) {
            return None;
        }
        let mut gval = GValue::zeroed();
        // SAFETY: property existence was verified above; `gval` is initialized to `G_TYPE_INT`.
        let value = unsafe {
            (self.api.g_value_init)(&mut gval, G_TYPE_INT);
            (self.api.g_object_get_property)(self.ptr, name.as_ptr(), &mut gval);
            let v = (self.api.g_value_get_int)(&gval);
            (self.api.g_value_unset)(&mut gval);
            v
        };
        Some(value)
    }

    pub(super) fn seek(&self, rate: f64, at_ns: i64, exact: bool) -> bool {
        let flags = GST_SEEK_FLAG_FLUSH
            | if exact { GST_SEEK_FLAG_ACCURATE } else { GST_SEEK_FLAG_KEY_UNIT };
        // SAFETY: `self.ptr` is a live `GstElement*`.
        let ok = unsafe {
            (self.api.gst_element_seek)(
                self.ptr,
                rate,
                GST_FORMAT_TIME,
                flags,
                GST_SEEK_TYPE_SET,
                at_ns.max(0),
                GST_SEEK_TYPE_NONE,
                -1,
            )
        };
        ok != 0
    }

    pub(super) fn query_duration_ns(&self) -> Option<i64> {
        let mut dur: i64 = -1;
        // SAFETY: `self.ptr` is a live `GstElement*` and `dur` is a valid out-pointer.
        let ok = unsafe { (self.api.gst_element_query_duration)(self.ptr, GST_FORMAT_TIME, &mut dur) };
        (ok != 0 && dur >= 0).then_some(dur)
    }

    pub(super) fn query_position_ns(&self) -> Option<i64> {
        let mut pos: i64 = -1;
        // SAFETY: `self.ptr` is a live `GstElement*` and `pos` is a valid out-pointer.
        let ok = unsafe { (self.api.gst_element_query_position)(self.ptr, GST_FORMAT_TIME, &mut pos) };
        (ok != 0 && pos >= 0).then_some(pos)
    }

    pub(super) fn bus(&self) -> Option<GstBusRef> {
        // SAFETY: `gst_element_get_bus` returns a new strong reference to the pipeline's bus.
        let ptr = unsafe { (self.api.gst_element_get_bus)(self.ptr) };
        (!ptr.is_null()).then_some(GstBusRef { api: self.api, ptr })
    }

    pub(super) fn appsink_configure(&self, caps: &GstCapsRef, sync: bool, drop: bool, max_buffers: u32) {
        // SAFETY: `self.ptr` is a live `GstAppSink` element and `caps.ptr` is a live `GstCaps`.
        unsafe {
            (self.api.gst_app_sink_set_caps)(self.ptr, caps.ptr.cast_const());
            (self.api.gst_app_sink_set_drop)(self.ptr, c_int::from(drop));
            (self.api.gst_app_sink_set_max_buffers)(self.ptr, max_buffers as c_uint);
            (self.api.gst_app_sink_set_emit_signals)(self.ptr, 0);
        }
        self.set_bool_prop(c"sync", sync);
    }

    pub(super) fn appsink_try_pull_sample(&self, timeout_ns: u64) -> Option<GstSampleRef> {
        // SAFETY: `self.ptr` is a live `GstAppSink`; returned sample (if non-null) is transfer-full.
        let ptr = unsafe { (self.api.gst_app_sink_try_pull_sample)(self.ptr, timeout_ns) };
        (!ptr.is_null()).then_some(GstSampleRef { api: self.api, ptr })
    }

    pub(super) fn appsink_try_pull_preroll(&self, timeout_ns: u64) -> Option<GstSampleRef> {
        // SAFETY: `self.ptr` is a live `GstAppSink`; returned sample (if non-null) is transfer-full.
        let ptr = unsafe { (self.api.gst_app_sink_try_pull_preroll)(self.ptr, timeout_ns) };
        (!ptr.is_null()).then_some(GstSampleRef { api: self.api, ptr })
    }

    /// Connects `playbin3`/`playbin`'s `source-setup` signal to attach custom HTTP headers to any
    /// source element exposing an `extra-headers` property (such as `souphttpsrc`).
    pub(super) fn connect_source_setup_headers(&self, headers: Vec<(String, String)>) {
        if headers.is_empty() {
            return;
        }
        let ctx = Box::into_raw(Box::new(HeadersSetupCtx { api: self.api, headers }));
        let handler: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) =
            on_source_setup_headers;
        let destroy: unsafe extern "C" fn(*mut c_void, *mut c_void) = drop_boxed::<HeadersSetupCtx>;
        // SAFETY: `self.ptr` is a live `playbin`/`playbin3`; `destroy` frees `ctx` on finalize.
        let id = unsafe {
            (self.api.g_signal_connect_data)(
                self.ptr,
                c"source-setup".as_ptr(),
                handler as *const c_void,
                ctx.cast::<c_void>(),
                destroy as *const c_void,
                0,
            )
        };
        if id == 0 {
            // SAFETY: signal connection failed so GLib will not invoke `drop_boxed`.
            drop(unsafe { Box::from_raw(ctx) });
        }
    }

    /// Connects `playbin3`/`playbin`'s `source-setup` signal to feed an in-memory [`MediaStream`]
    /// through GStreamer's `appsrc` (`appsrc://`).
    pub(super) fn connect_source_setup_stream(&self, stream: MediaStream) {
        let ctx = Box::into_raw(Box::new(StreamSetupCtx { api: self.api, stream }));
        let handler: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) =
            on_source_setup_stream;
        let destroy: unsafe extern "C" fn(*mut c_void, *mut c_void) = drop_boxed::<StreamSetupCtx>;
        // SAFETY: `self.ptr` is a live `playbin`/`playbin3`; `destroy` frees `ctx` on finalize.
        let id = unsafe {
            (self.api.g_signal_connect_data)(
                self.ptr,
                c"source-setup".as_ptr(),
                handler as *const c_void,
                ctx.cast::<c_void>(),
                destroy as *const c_void,
                0,
            )
        };
        if id == 0 {
            // SAFETY: signal connection failed so GLib will not invoke `drop_boxed`.
            drop(unsafe { Box::from_raw(ctx) });
        }
    }
}

struct HeadersSetupCtx {
    api: GstApi,
    headers: Vec<(String, String)>,
}

struct StreamSetupCtx {
    api: GstApi,
    stream: MediaStream,
}

struct AppSrcFeedCtx {
    api: GstApi,
    stream: MediaStream,
    offset: AtomicU64,
}

unsafe extern "C" fn drop_boxed<T>(data: *mut c_void, _closure: *mut c_void) {
    if !data.is_null() {
        // SAFETY: `data` was allocated with `Box::into_raw` and GLib calls `GClosureNotify` once.
        drop(unsafe { Box::from_raw(data.cast::<T>()) });
    }
}

unsafe extern "C" fn on_source_setup_headers(
    _playbin: *mut c_void,
    source: *mut c_void,
    user_data: *mut c_void,
) {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if source.is_null() || user_data.is_null() {
            return;
        }
        // SAFETY: `user_data` points to a live `HeadersSetupCtx` owned by the signal closure.
        let ctx = unsafe { &*user_data.cast::<HeadersSetupCtx>() };
        if !has_property(ctx.api, source, c"extra-headers") {
            return;
        }
        // SAFETY: populates a `GstStructure` with validated header strings, assigns `extra-headers`,
        // then frees the structure and unsets `GValue`.
        unsafe {
            let st = (ctx.api.gst_structure_new_empty)(c"extra-headers".as_ptr());
            if st.is_null() {
                return;
            }
            for (name, value) in &ctx.headers {
                let (Ok(c_name), Ok(c_val)) = (CString::new(name.trim()), CString::new(value.as_str()))
                else {
                    continue;
                };
                let mut gval = GValue::zeroed();
                (ctx.api.g_value_init)(&mut gval, G_TYPE_STRING);
                (ctx.api.g_value_set_string)(&mut gval, c_val.as_ptr());
                (ctx.api.gst_structure_set_value)(st, c_name.as_ptr(), &gval);
                (ctx.api.g_value_unset)(&mut gval);
            }
            let mut boxed = GValue::zeroed();
            let st_type = (ctx.api.gst_structure_get_type)();
            (ctx.api.g_value_init)(&mut boxed, st_type);
            (ctx.api.g_value_set_boxed)(&mut boxed, st.cast_const());
            (ctx.api.g_object_set_property)(source, c"extra-headers".as_ptr(), &boxed);
            (ctx.api.g_value_unset)(&mut boxed);
            (ctx.api.gst_structure_free)(st);
        }
    }))
    .ok();
}

unsafe extern "C" fn on_source_setup_stream(
    _playbin: *mut c_void,
    source: *mut c_void,
    user_data: *mut c_void,
) {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if source.is_null() || user_data.is_null() {
            return;
        }
        // SAFETY: `user_data` points to a live `StreamSetupCtx` owned by the signal closure.
        let ctx = unsafe { &*user_data.cast::<StreamSetupCtx>() };
        let len = i64::try_from(ctx.stream.len()).unwrap_or(-1);
        // SAFETY: `source` is the `appsrc` element created by `playbin` for `appsrc://`.
        unsafe {
            (ctx.api.gst_app_src_set_size)(source, len);
            (ctx.api.gst_app_src_set_stream_type)(source, GST_APP_STREAM_TYPE_RANDOM_ACCESS);
            (ctx.api.gst_util_set_object_arg)(source, c"format".as_ptr(), c"bytes".as_ptr());
        }
        let feed = Arc::new(AppSrcFeedCtx {
            api: ctx.api,
            stream: ctx.stream.clone(),
            offset: AtomicU64::new(0),
        });
        let destroy_feed: unsafe extern "C" fn(*mut c_void, *mut c_void) =
            drop_boxed::<Arc<AppSrcFeedCtx>>;
        let need_ptr = Box::into_raw(Box::new(Arc::clone(&feed)));
        let need_handler: unsafe extern "C" fn(*mut c_void, c_uint, *mut c_void) =
            on_appsrc_need_data;
        // SAFETY: connects `need-data` on `source`; `destroy_feed` frees `need_ptr` on destroy.
        let need_id = unsafe {
            (ctx.api.g_signal_connect_data)(
                source,
                c"need-data".as_ptr(),
                need_handler as *const c_void,
                need_ptr.cast::<c_void>(),
                destroy_feed as *const c_void,
                0,
            )
        };
        if need_id == 0 {
            // SAFETY: connection failed; reclaim `need_ptr`.
            drop(unsafe { Box::from_raw(need_ptr) });
        }
        let seek_ptr = Box::into_raw(Box::new(feed));
        let seek_handler: unsafe extern "C" fn(*mut c_void, u64, *mut c_void) -> c_int =
            on_appsrc_seek_data;
        // SAFETY: connects `seek-data` on `source`; `destroy_feed` frees `seek_ptr` on destroy.
        let seek_id = unsafe {
            (ctx.api.g_signal_connect_data)(
                source,
                c"seek-data".as_ptr(),
                seek_handler as *const c_void,
                seek_ptr.cast::<c_void>(),
                destroy_feed as *const c_void,
                0,
            )
        };
        if seek_id == 0 {
            // SAFETY: connection failed; reclaim `seek_ptr`.
            drop(unsafe { Box::from_raw(seek_ptr) });
        }
    }))
    .ok();
}

unsafe extern "C" fn on_appsrc_need_data(
    appsrc: *mut c_void,
    length: c_uint,
    user_data: *mut c_void,
) {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if appsrc.is_null() || user_data.is_null() {
            return;
        }
        // SAFETY: `user_data` points to a live `Arc<AppSrcFeedCtx>` owned by the signal closure.
        let ctx = unsafe { &*user_data.cast::<Arc<AppSrcFeedCtx>>() };
        let total = ctx.stream.len();
        let pos = ctx.offset.load(Ordering::Acquire);
        if pos >= total {
            // SAFETY: `appsrc` is a live `GstAppSrc*`.
            let _flow = unsafe { (ctx.api.gst_app_src_end_of_stream)(appsrc) };
            return;
        }
        let want = if length == 0 {
            APPSRC_DEFAULT_CHUNK
        } else {
            (length as usize).clamp(4096, APPSRC_MAX_CHUNK)
        };
        let remaining = usize::try_from(total - pos).unwrap_or(APPSRC_MAX_CHUNK);
        let mut buf = vec![0u8; want.min(remaining)];
        let read = match ctx.stream.read_at(pos, &mut buf) {
            Ok(n) if n > 0 => n.min(buf.len()),
            _ => {
                // SAFETY: `appsrc` is a live `GstAppSrc*`.
                let _flow = unsafe { (ctx.api.gst_app_src_end_of_stream)(appsrc) };
                return;
            }
        };
        // SAFETY: `read <= buf.len()`; allocates a `GstBuffer` of `read` bytes, fills it from
        // `buf[..read]`, and transfers ownership to `gst_app_src_push_buffer` (which unrefs the
        // buffer even on non-OK flow returns).
        unsafe {
            let gst_buf = (ctx.api.gst_buffer_new_allocate)(ptr::null_mut(), read, ptr::null_mut());
            if gst_buf.is_null() {
                let _flow = (ctx.api.gst_app_src_end_of_stream)(appsrc);
                return;
            }
            let _filled = (ctx.api.gst_buffer_fill)(gst_buf, 0, buf.as_ptr().cast::<c_void>(), read);
            ctx.offset.store(pos.saturating_add(read as u64), Ordering::Release);
            let _flow = (ctx.api.gst_app_src_push_buffer)(appsrc, gst_buf);
        }
    }))
    .ok();
}

unsafe extern "C" fn on_appsrc_seek_data(
    _appsrc: *mut c_void,
    offset: u64,
    user_data: *mut c_void,
) -> c_int {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if user_data.is_null() {
            return 0;
        }
        // SAFETY: `user_data` points to a live `Arc<AppSrcFeedCtx>` owned by the signal closure.
        let ctx = unsafe { &*user_data.cast::<Arc<AppSrcFeedCtx>>() };
        if offset <= ctx.stream.len() {
            ctx.offset.store(offset, Ordering::Release);
            1
        } else {
            0
        }
    }))
    .unwrap_or(0)
}

/// Owned reference to a `GstBus`.
pub(super) struct GstBusRef {
    api: GstApi,
    ptr: *mut c_void,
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
    pub(super) fn pop(&self) -> Option<BusEvent> {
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
            GST_MESSAGE_DURATION_CHANGED => BusEvent::DurationChanged,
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
                BusEvent::Error(format_gst_error(&message, debug_str.as_deref()))
            }
            other => self.parse_extended(msg, other),
        }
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
        let mut has_audio = false;
        // SAFETY: `coll` is a live `GstStreamCollection*`; elements returned by
        // `gst_stream_collection_get_stream` are borrowed (transfer-none).
        unsafe {
            let n = coll_size(coll);
            for i in 0..n {
                let s = coll_stream(coll, i);
                if !s.is_null() && (stream_type(s) & GST_STREAM_TYPE_AUDIO) != 0 {
                    has_audio = true;
                    break;
                }
            }
            (self.api.gst_object_unref)(coll);
        }
        BusEvent::StreamCollection { has_audio }
    }
}

/// Owned reference to a `GstCaps`.
pub(super) struct GstCapsRef {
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
    pub(super) fn from_str(api: GstApi, caps: &CStr) -> Result<Self, String> {
        // SAFETY: `caps` is NUL-terminated; returned pointer (if non-null) is owned.
        let ptr = unsafe { (api.gst_caps_from_string)(caps.as_ptr()) };
        if ptr.is_null() {
            return Err(format!("invalid GStreamer caps: {}", caps.to_string_lossy()));
        }
        Ok(Self { api, ptr })
    }
}

/// Owned reference to a `GstSample` pulled from `appsink`.
pub(super) struct GstSampleRef {
    api: GstApi,
    ptr: *mut c_void,
}

impl Drop for GstSampleRef {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` is an owned `GstSample*` (`GstMiniObject` subclass).
            unsafe { (self.api.gst_mini_object_unref)(self.ptr) };
            self.ptr = ptr::null_mut();
        }
    }
}

impl GstSampleRef {
    /// Extracts the decoded video frame, negotiated caps, and optional presentation timestamp
    /// (in seconds) from this `GstSample`.
    pub(super) fn unpack(&self) -> Result<(ByteFrame, NegotiatedCaps, Option<f64>), String> {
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

        let caps = parse_caps(self.api, caps_ptr.cast_const())?;
        // SAFETY: `buf_ptr` is a live `GstBuffer*` matching GStreamer 1.0's public struct layout.
        let pts = gst_ns_to_secs(unsafe { (*buf_ptr.cast::<GstBuffer>()).pts });

        let mut map_info = GstMapInfo::zeroed();
        // SAFETY: `buf_ptr` is a live `GstBuffer*` and `map_info` is zero-initialized.
        if unsafe { (self.api.gst_buffer_map)(buf_ptr, &mut map_info, GST_MAP_READ) } == 0 {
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
        let guard = UnmapGuard { api: self.api, buf: buf_ptr, info: map_info };

        if guard.info.data.is_null() || guard.info.size == 0 {
            return Err("mapped GStreamer video buffer is empty".into());
        }
        // SAFETY: `gst_buffer_map` guarantees `data` is valid for `size` readable bytes until
        // `guard` drops.
        let data = unsafe { std::slice::from_raw_parts(guard.info.data, guard.info.size) };
        let (planes, n_planes) = read_plane_layouts(self.api, buf_ptr, &caps, data.len())?;
        let frame = unpack_video_frame(&caps, data, &planes[..n_planes])?;
        Ok((frame, caps, pts))
    }
}

fn parse_caps(api: GstApi, caps_ptr: *const c_void) -> Result<NegotiatedCaps, String> {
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
    let fmt_name = unsafe { CStr::from_ptr(fmt_ptr) }.to_string_lossy();
    let format = GstPixelFormat::parse(&fmt_name)
        .ok_or_else(|| format!("unsupported GStreamer video format '{fmt_name}'"))?;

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

    Ok(NegotiatedCaps {
        width: w as u32,
        height: h as u32,
        format,
        full_range,
        color,
        frame_duration,
    })
}

fn read_plane_layouts(
    api: GstApi,
    buf_ptr: *mut c_void,
    caps: &NegotiatedCaps,
    buf_len: usize,
) -> Result<([PlaneLayout; 2], usize), String> {
    let Some(video_meta_api_get_type) = api.gst_video_meta_api_get_type else {
        return default_plane_layouts(caps, buf_len);
    };
    // SAFETY: `gst_video_meta_api_get_type` returns `GST_VIDEO_META_API_TYPE`, and `buf_ptr` is
    // a live `GstBuffer*`; `gst_buffer_get_meta` returns NULL or a borrowed `GstVideoMeta*`
    // whose first field is `GstMeta`.
    let meta = unsafe {
        let api_type = video_meta_api_get_type();
        if api_type == 0 {
            ptr::null_mut()
        } else {
            (api.gst_buffer_get_meta)(buf_ptr, api_type).cast::<GstVideoMeta>()
        }
    };
    if meta.is_null() {
        return default_plane_layouts(caps, buf_len);
    }
    // SAFETY: `meta` is a non-null `GstVideoMeta*` borrowed from `buf_ptr`.
    let (n_planes, offsets, strides) =
        unsafe { ((*meta).n_planes as usize, (*meta).offset, (*meta).stride) };
    let expected = match caps.format {
        GstPixelFormat::Nv12 => 2,
        GstPixelFormat::Bgra | GstPixelFormat::Rgba => 1,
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