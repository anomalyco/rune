//! Owned GStreamer elements, their properties, and source-setup callbacks.

use std::ffi::{CStr, CString, c_int, c_uint, c_void};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::video::MediaStream;
use crate::video::linux::abi::{
    GST_APP_STREAM_TYPE_RANDOM_ACCESS, GST_FORMAT_TIME, GST_SEEK_FLAG_ACCURATE, GST_SEEK_FLAG_FLUSH,
    GST_SEEK_FLAG_KEY_UNIT, GST_SEEK_TYPE_NONE, GST_SEEK_TYPE_SET, G_TYPE_BOOLEAN, G_TYPE_DOUBLE,
    G_TYPE_INT, G_TYPE_STRING, GValue, GstApi, GstState, GstStateChange, has_property,
};
use crate::video::linux::state::format_missing_element_error;

use super::{GstBusRef, GstCapsRef, GstSampleRef};

// Chunk bounds for `appsrc` reads.
const APPSRC_DEFAULT_CHUNK: usize = 64 * 1024;
const APPSRC_MAX_CHUNK: usize = 256 * 1024;

/// Owned, sunk reference to a `GstElement` (always released with `gst_object_unref` on `Drop`).
pub(in crate::video::linux) struct GstElementRef {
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
    pub(in crate::video::linux) fn make(api: GstApi, factory: &CStr) -> Result<Self, String> {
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

    pub(in crate::video::linux) fn set_state(&self, state: GstState) -> GstStateChange {
        // SAFETY: `self.ptr` is a live `GstElement*`.
        let ret = unsafe { (self.api.gst_element_set_state)(self.ptr, state as c_int) };
        GstStateChange::from_raw(ret)
    }

    pub(in crate::video::linux) fn set_null(&self) {
        let _state = self.set_state(GstState::Null);
    }

    pub(in crate::video::linux) fn set_bool_prop(&self, name: &CStr, value: bool) {
        let mut gval = GValue::zeroed();
        // SAFETY: `gval` is initialized as `G_TYPE_BOOLEAN` and unset after `g_object_set_property`.
        unsafe {
            (self.api.g_value_init)(&mut gval, G_TYPE_BOOLEAN);
            (self.api.g_value_set_boolean)(&mut gval, c_int::from(value));
            (self.api.g_object_set_property)(self.ptr, name.as_ptr(), &gval);
            (self.api.g_value_unset)(&mut gval);
        }
    }

    pub(in crate::video::linux) fn set_double_prop(&self, name: &CStr, value: f64) {
        let mut gval = GValue::zeroed();
        // SAFETY: `gval` is initialized as `G_TYPE_DOUBLE` and unset after `g_object_set_property`.
        unsafe {
            (self.api.g_value_init)(&mut gval, G_TYPE_DOUBLE);
            (self.api.g_value_set_double)(&mut gval, value);
            (self.api.g_object_set_property)(self.ptr, name.as_ptr(), &gval);
            (self.api.g_value_unset)(&mut gval);
        }
    }

    pub(in crate::video::linux) fn set_string_prop(&self, name: &CStr, value: &CStr) {
        let mut gval = GValue::zeroed();
        // SAFETY: `gval` is initialized as `G_TYPE_STRING`, copies `value`, and is unset afterward.
        unsafe {
            (self.api.g_value_init)(&mut gval, G_TYPE_STRING);
            (self.api.g_value_set_string)(&mut gval, value.as_ptr());
            (self.api.g_object_set_property)(self.ptr, name.as_ptr(), &gval);
            (self.api.g_value_unset)(&mut gval);
        }
    }

    pub(in crate::video::linux) fn set_element_prop(&self, name: &CStr, child: &GstElementRef) {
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

    pub(in crate::video::linux) fn set_arg(&self, name: &CStr, value: &CStr) {
        // SAFETY: `self.ptr` is a live `GstElement*` and both strings are NUL-terminated.
        unsafe { (self.api.gst_util_set_object_arg)(self.ptr, name.as_ptr(), value.as_ptr()) };
    }

    pub(in crate::video::linux) fn get_int_prop(&self, name: &CStr) -> Option<i32> {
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

    pub(in crate::video::linux) fn seek(&self, rate: f64, at_ns: i64, exact: bool) -> bool {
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

    pub(in crate::video::linux) fn query_duration_ns(&self) -> Option<i64> {
        let mut dur: i64 = -1;
        // SAFETY: `self.ptr` is a live `GstElement*` and `dur` is a valid out-pointer.
        let ok = unsafe { (self.api.gst_element_query_duration)(self.ptr, GST_FORMAT_TIME, &mut dur) };
        (ok != 0 && dur >= 0).then_some(dur)
    }

    pub(in crate::video::linux) fn query_position_ns(&self) -> Option<i64> {
        let mut pos: i64 = -1;
        // SAFETY: `self.ptr` is a live `GstElement*` and `pos` is a valid out-pointer.
        let ok = unsafe { (self.api.gst_element_query_position)(self.ptr, GST_FORMAT_TIME, &mut pos) };
        (ok != 0 && pos >= 0).then_some(pos)
    }

    pub(in crate::video::linux) fn bus(&self) -> Option<GstBusRef> {
        // SAFETY: `gst_element_get_bus` returns a new strong reference to the pipeline's bus.
        let ptr = unsafe { (self.api.gst_element_get_bus)(self.ptr) };
        (!ptr.is_null()).then_some(GstBusRef { api: self.api, ptr })
    }

    pub(in crate::video::linux) fn appsink_configure(&self, caps: &GstCapsRef, sync: bool, drop: bool, max_buffers: u32) {
        // SAFETY: `self.ptr` is a live `GstAppSink` element and `caps.ptr` is a live `GstCaps`.
        unsafe {
            (self.api.gst_app_sink_set_caps)(self.ptr, caps.ptr.cast_const());
            (self.api.gst_app_sink_set_drop)(self.ptr, c_int::from(drop));
            (self.api.gst_app_sink_set_max_buffers)(self.ptr, max_buffers as c_uint);
            (self.api.gst_app_sink_set_emit_signals)(self.ptr, 0);
        }
        self.set_bool_prop(c"sync", sync);
    }

    pub(in crate::video::linux) fn appsink_try_pull_sample(&self, timeout_ns: u64) -> Option<GstSampleRef> {
        // SAFETY: `self.ptr` is a live `GstAppSink`; returned sample (if non-null) is transfer-full.
        let ptr = unsafe { (self.api.gst_app_sink_try_pull_sample)(self.ptr, timeout_ns) };
        (!ptr.is_null()).then_some(GstSampleRef { api: self.api, ptr })
    }

    pub(in crate::video::linux) fn appsink_try_pull_preroll(&self, timeout_ns: u64) -> Option<GstSampleRef> {
        // SAFETY: `self.ptr` is a live `GstAppSink`; returned sample (if non-null) is transfer-full.
        let ptr = unsafe { (self.api.gst_app_sink_try_pull_preroll)(self.ptr, timeout_ns) };
        (!ptr.is_null()).then_some(GstSampleRef { api: self.api, ptr })
    }

    pub(in crate::video::linux) fn appsink_downgrade_to_system_memory(&self) {
        super::dmabuf::appsink_downgrade_to_system_memory(self.api, self.ptr);
    }

    pub(in crate::video::linux) fn connect_gpu_decoder_sort(
        &self,
        gpu: crate::native_surface::linux::RenderGpuInfo,
    ) {
        super::dmabuf::connect_gpu_decoder_sort(self.api, self.ptr, gpu);
    }

    /// Connects `playbin3`/`playbin`'s `source-setup` signal to attach custom HTTP headers to any
    /// source element exposing an `extra-headers` property (such as `souphttpsrc`).
    pub(in crate::video::linux) fn connect_source_setup_headers(&self, headers: Vec<(String, String)>) {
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
    pub(in crate::video::linux) fn connect_source_setup_stream(&self, stream: MediaStream) {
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
