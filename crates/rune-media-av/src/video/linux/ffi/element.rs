//! Owned GStreamer elements, their properties, and source-setup callbacks.

use std::ffi::{CStr, CString, c_int, c_uint, c_void};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::video::linux::abi::{
    GST_APP_STREAM_TYPE_RANDOM_ACCESS, GST_FORMAT_TIME, GST_ITERATOR_DONE, GST_ITERATOR_OK,
    GST_ITERATOR_RESYNC, GST_SEEK_FLAG_ACCURATE, GST_SEEK_FLAG_FLUSH, GST_SEEK_FLAG_KEY_UNIT,
    GST_SEEK_TYPE_NONE, GST_SEEK_TYPE_SET, G_TYPE_BOOLEAN, G_TYPE_DOUBLE, G_TYPE_INT,
    G_TYPE_STRING, GValue, GstApi, GstState, GstStateChange, has_property,
};
use crate::video::linux::lifecycle::MediaStreamSlot;
use crate::video::linux::state::{
    GST_CLOCK_TIME_NONE, format_missing_element_error, is_playsink_element_name,
};

use super::{GstBusRef, GstCapsRef, GstSampleRef};

// Chunk bounds for `appsrc` reads.
pub(super) const APPSRC_DEFAULT_CHUNK: usize = 64 * 1024;
pub(super) const APPSRC_MAX_CHUNK: usize = 256 * 1024;

/// Computes how many bytes `on_appsrc_need_data` reads for a GStreamer `need-data` length hint.
///
/// A zero length falls back to [`APPSRC_DEFAULT_CHUNK`]. Non-zero lengths are honored without a
/// minimum floor so random-access demuxers (such as `qtdemux` pulling 8–16 byte MP4 box headers)
/// receive buffers no larger than requested, while still capping reads at [`APPSRC_MAX_CHUNK`].
pub(super) fn appsrc_chunk_size(length: c_uint) -> usize {
    if length == 0 {
        APPSRC_DEFAULT_CHUNK
    } else {
        (length as usize).min(APPSRC_MAX_CHUNK)
    }
}

/// Owned, sunk reference to a `GstElement` (always released with `gst_object_unref` on `Drop`).
pub(crate) struct GstElementRef {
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
    /// Returns `true` if a GStreamer element factory named `factory` is registered.
    pub(crate) fn factory_exists(api: GstApi, factory: &CStr) -> bool {
        let Some(find) = api.gst_element_factory_find else {
            return false;
        };
        // SAFETY: `factory` is NUL-terminated; the returned `GstElementFactory*` (if non-null) is
        // transfer-full and released immediately via `gst_object_unref`.
        unsafe {
            let ptr = find(factory.as_ptr());
            if ptr.is_null() {
                false
            } else {
                (api.gst_object_unref)(ptr);
                true
            }
        }
    }

    /// Creates a new `GstPipeline` element and immediately sinks its floating reference.
    pub(crate) fn make_pipeline(api: GstApi, name: &CStr) -> Result<Self, String> {
        let Some(new_pipeline) = api.gst_pipeline_new else {
            return Err("GStreamer symbol 'gst_pipeline_new' is unavailable".into());
        };
        // SAFETY: `name` is NUL-terminated; `gst_pipeline_new` returns a floating `GstElement*`
        // (or NULL on failure).
        let raw = unsafe { new_pipeline(name.as_ptr()) };
        if raw.is_null() {
            return Err("failed to create GStreamer pipeline".into());
        }
        // SAFETY: `raw` is a freshly created `GstPipeline`; sinking gives one strong reference.
        let sunk = unsafe { (api.gst_object_ref_sink)(raw) };
        Ok(Self { api, ptr: sunk })
    }

    /// Adds `child` to this `GstBin`/`GstPipeline`, leaving `child`'s own strong reference intact.
    pub(crate) fn bin_add(&self, child: &GstElementRef) -> bool {
        let Some(bin_add) = self.api.gst_bin_add else {
            return false;
        };
        // SAFETY: `self.ptr` is a live `GstBin*` and `child.ptr` is a live, already-sunk
        // `GstElement*`; `gst_bin_add` acquires its own ref via `gst_object_ref_sink` on success.
        unsafe { bin_add(self.ptr, child.ptr) != 0 }
    }

    /// Links `self`'s source pad to `downstream`'s sink pad inside the same bin.
    pub(crate) fn link(&self, downstream: &GstElementRef) -> bool {
        let Some(link) = self.api.gst_element_link else {
            return false;
        };
        // SAFETY: both pointers are live `GstElement*`s; `gst_element_link` borrows both refs.
        unsafe { link(self.ptr, downstream.ptr) != 0 }
    }

    /// Creates an element by factory name and immediately sinks its floating reference.
    pub(crate) fn make(api: GstApi, factory: &CStr) -> Result<Self, String> {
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

    pub(crate) fn set_state(&self, state: GstState) -> GstStateChange {
        // SAFETY: `self.ptr` is a live `GstElement*`.
        let ret = unsafe { (self.api.gst_element_set_state)(self.ptr, state as c_int) };
        GstStateChange::from_raw(ret)
    }

    /// Transitions this element to `GST_STATE_NULL` and returns `true` only when `GST_STATE_NULL`
    /// is confirmed (`Success` / `NoPreroll`, or settled via `gst_element_get_state` if `Async`).
    pub(crate) fn set_null(&self) -> bool {
        match self.set_state(GstState::Null) {
            GstStateChange::Success | GstStateChange::NoPreroll => true,
            GstStateChange::Async => {
                let Some(get_state) = self.api.gst_element_get_state else {
                    return false;
                };
                let mut current: c_int = 0;
                let mut pending: c_int = 0;
                // SAFETY: `self.ptr` is a live `GstElement*`; `current` and `pending` are valid
                // out-pointers. `GST_CLOCK_TIME_NONE` waits for the pending transition to settle.
                let ret =
                    unsafe { get_state(self.ptr, &mut current, &mut pending, GST_CLOCK_TIME_NONE) };
                matches!(
                    GstStateChange::from_raw(ret),
                    GstStateChange::Success | GstStateChange::NoPreroll
                ) && current == GstState::Null as c_int
            }
            GstStateChange::Failure => false,
        }
    }

    /// Sends `GST_EVENT_FLUSH_START` to unblock streaming threads waiting downstream.
    /// `gst_element_send_event` takes ownership of the event even when returning `0`.
    pub(crate) fn send_flush_start(&self) {
        let (Some(new_flush), Some(send_event)) =
            (self.api.gst_event_new_flush_start, self.api.gst_element_send_event)
        else {
            return;
        };
        // SAFETY: `gst_event_new_flush_start` returns a transfer-full `GstEvent*`, and
        // `gst_element_send_event` consumes it unconditionally (never unref after sending).
        unsafe {
            let ev = new_flush();
            if !ev.is_null() {
                let _sent = send_event(self.ptr, ev);
            }
        }
    }

    /// Queries the element's state with a bounded wait and returns `true` if a state transition
    /// is still asynchronous (e.g. an audio sink blocked in ALSA/PipeWire `prepare()`).
    pub(in crate::video::linux) fn is_state_async(&self, timeout_ns: u64) -> bool {
        let Some(get_state) = self.api.gst_element_get_state else {
            return false;
        };
        let mut current: c_int = 0;
        let mut pending: c_int = 0;
        // SAFETY: `self.ptr` is a live `GstElement*`; `current` and `pending` are valid out-ptrs.
        let ret = unsafe { get_state(self.ptr, &mut current, &mut pending, timeout_ns) };
        GstStateChange::from_raw(ret) == GstStateChange::Async
    }

    /// Collects and refs all direct non-`playsink` children of a `playbin`/`playbin3` bin,
    /// frees the `GstIterator` first (respecting its lock cookie), and then flushes, stops to
    /// `GST_STATE_NULL`, and unrefs each collected child.
    ///
    /// Returns `true` only when iteration reached `GST_ITERATOR_DONE` cleanly AND every
    /// non-`playsink` child confirmed `GST_STATE_NULL` (`Success` or `NoPreroll`).
    /// Leaving `playsink` untouched avoids deadlocking on `GstAudioBaseSink`'s ringbuffer lock
    /// if `snd_pcm_pipewire_prepare` is blocked while still stopping decoders and `appsrc`.
    pub(in crate::video::linux) fn stop_non_playsink_children(&self) -> bool {
        let (
            Some(iterate_elements),
            Some(iter_next),
            Some(iter_resync),
            Some(iter_free),
            Some(obj_ref),
            Some(get_name),
            Some(get_object),
        ) = (
            self.api.gst_bin_iterate_elements,
            self.api.gst_iterator_next,
            self.api.gst_iterator_resync,
            self.api.gst_iterator_free,
            self.api.gst_object_ref,
            self.api.gst_object_get_name,
            self.api.g_value_get_object,
        )
        else {
            return false;
        };

        struct IterGuard {
            free: unsafe extern "C" fn(*mut c_void),
            ptr: *mut c_void,
        }
        impl Drop for IterGuard {
            fn drop(&mut self) {
                if !self.ptr.is_null() {
                    // SAFETY: `self.ptr` is an owned `GstIterator*` freed once.
                    unsafe { (self.free)(self.ptr) };
                    self.ptr = ptr::null_mut();
                }
            }
        }

        // SAFETY: `self.ptr` is a `playbin`/`playbin3` (`GstBin` subclass).
        let it = unsafe { iterate_elements(self.ptr) };
        if it.is_null() {
            return false;
        }
        let guard = IterGuard { free: iter_free, ptr: it };

        let mut children: Vec<GstElementRef> = Vec::new();
        let mut resyncs = 0usize;
        let mut iter_complete = false;
        let mut all_collected = true;
        loop {
            let mut gval = GValue::zeroed();
            // SAFETY: `guard.ptr` is a live `GstIterator*` and `gval` is zero-initialized.
            let res = unsafe { iter_next(guard.ptr, &mut gval) };
            match res {
                GST_ITERATOR_OK => {
                    // SAFETY: `gval` holds a `GstElement*` object; `g_value_get_object` borrows
                    // it, `gst_object_get_name` returns a GLib-owned string freed via `g_free`,
                    // `gst_object_ref` adds an owned ref for `GstElementRef`, and `g_value_unset`
                    // releases the iterator's temporary reference.
                    unsafe {
                        let elem = get_object(&gval);
                        if !elem.is_null() {
                            let name_ptr = get_name(elem);
                            let skip = if name_ptr.is_null() {
                                false
                            } else {
                                let matched =
                                    is_playsink_element_name(&CStr::from_ptr(name_ptr).to_string_lossy());
                                (self.api.g_free)(name_ptr.cast::<c_void>());
                                matched
                            };
                            if !skip {
                                let reffed = obj_ref(elem);
                                if !reffed.is_null() {
                                    children.push(GstElementRef { api: self.api, ptr: reffed });
                                } else {
                                    all_collected = false;
                                }
                            }
                        } else {
                            all_collected = false;
                        }
                        (self.api.g_value_unset)(&mut gval);
                    }
                }
                GST_ITERATOR_RESYNC => {
                    if gval.g_type != 0 {
                        // SAFETY: `gval` was initialized by `gst_iterator_next`.
                        unsafe { (self.api.g_value_unset)(&mut gval) };
                    }
                    children.clear();
                    all_collected = true;
                    resyncs += 1;
                    if resyncs > 8 {
                        break;
                    }
                    // SAFETY: `guard.ptr` is a live `GstIterator*`.
                    unsafe { iter_resync(guard.ptr) };
                }
                GST_ITERATOR_DONE => {
                    if gval.g_type != 0 {
                        // SAFETY: `gval` was initialized by `gst_iterator_next`.
                        unsafe { (self.api.g_value_unset)(&mut gval) };
                    }
                    iter_complete = true;
                    break;
                }
                _ => {
                    if gval.g_type != 0 {
                        // SAFETY: `gval` was initialized by `gst_iterator_next`.
                        unsafe { (self.api.g_value_unset)(&mut gval) };
                    }
                    break;
                }
            }
        }
        // Free `GstIterator` BEFORE flushing, stopping, or unreffing any collected child.
        drop(guard);

        let mut all_stopped = iter_complete && all_collected;
        for child in children {
            child.send_flush_start();
            if !matches!(
                child.set_state(GstState::Null),
                GstStateChange::Success | GstStateChange::NoPreroll
            ) {
                all_stopped = false;
            }
        }
        all_stopped
    }

    pub(crate) fn set_bool_prop(&self, name: &CStr, value: bool) {
        let mut gval = GValue::zeroed();
        // SAFETY: `gval` is initialized as `G_TYPE_BOOLEAN` and unset after `g_object_set_property`.
        unsafe {
            (self.api.g_value_init)(&mut gval, G_TYPE_BOOLEAN);
            (self.api.g_value_set_boolean)(&mut gval, c_int::from(value));
            (self.api.g_object_set_property)(self.ptr, name.as_ptr(), &gval);
            (self.api.g_value_unset)(&mut gval);
        }
    }

    pub(crate) fn set_int_prop(&self, name: &CStr, value: i32) {
        let mut gval = GValue::zeroed();
        // SAFETY: `gval` is initialized as `G_TYPE_INT` and unset after `g_object_set_property`.
        unsafe {
            (self.api.g_value_init)(&mut gval, G_TYPE_INT);
            (self.api.g_value_set_int)(&mut gval, value);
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

    pub(crate) fn has_property(&self, name: &CStr) -> bool {
        has_property(self.api, self.ptr, name)
    }

    pub(crate) fn set_string_prop(&self, name: &CStr, value: &CStr) {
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

    pub(crate) fn bus(&self) -> Option<GstBusRef> {
        // SAFETY: `gst_element_get_bus` returns a new strong reference to the pipeline's bus.
        let ptr = unsafe { (self.api.gst_element_get_bus)(self.ptr) };
        (!ptr.is_null()).then(|| GstBusRef {
            api: self.api,
            ptr,
            missing_plugins: std::cell::RefCell::new(Vec::new()),
        })
    }

    pub(crate) fn appsink_configure(&self, caps: &GstCapsRef, sync: bool, drop: bool, max_buffers: u32) {
        // SAFETY: `self.ptr` is a live `GstAppSink` element and `caps.ptr` is a live `GstCaps`.
        unsafe {
            (self.api.gst_app_sink_set_caps)(self.ptr, caps.ptr.cast_const());
            (self.api.gst_app_sink_set_drop)(self.ptr, c_int::from(drop));
            (self.api.gst_app_sink_set_max_buffers)(self.ptr, max_buffers as c_uint);
            (self.api.gst_app_sink_set_emit_signals)(self.ptr, 0);
        }
        self.set_bool_prop(c"sync", sync);
    }

    /// Replaces this `appsink`'s caps and pushes `GST_EVENT_RECONFIGURE` upstream on `"sink"`.
    pub(crate) fn appsink_set_caps_and_reconfigure(&self, caps: &GstCapsRef) {
        // SAFETY: `self.ptr` is a live `GstAppSink*` and `caps.ptr` is a live `GstCaps*`.
        unsafe { (self.api.gst_app_sink_set_caps)(self.ptr, caps.ptr.cast_const()) };
        let (Some(get_static_pad), Some(new_reconfigure), Some(push_event)) = (
            self.api.gst_element_get_static_pad,
            self.api.gst_event_new_reconfigure,
            self.api.gst_pad_push_event,
        ) else {
            return;
        };
        // SAFETY: `self.ptr` is a live `GstAppSink*`; `"sink"` is its static sink pad (transfer-full).
        let pad = unsafe { get_static_pad(self.ptr, c"sink".as_ptr()) };
        if pad.is_null() {
            return;
        }
        // SAFETY: `gst_event_new_reconfigure` returns a transfer-full `GstEvent*`, which
        // `gst_pad_push_event` consumes unconditionally when pushing upstream.
        unsafe {
            let ev = new_reconfigure();
            if !ev.is_null() {
                let _pushed = push_event(pad, ev);
            }
            (self.api.gst_object_unref)(pad);
        }
    }

    pub(crate) fn appsink_try_pull_sample(&self, timeout_ns: u64) -> Option<GstSampleRef> {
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

    pub(in crate::video::linux) fn connect_skip_audio_autoplug(&self) {
        super::dmabuf::connect_skip_audio_autoplug(self.api, self.ptr);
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

    /// Connects `playbin3`/`playbin`'s `source-setup` signal to feed an in-memory
    /// [`MediaStreamSlot`] through GStreamer's `appsrc` (`appsrc://`).
    pub(in crate::video::linux) fn connect_source_setup_stream(&self, stream: MediaStreamSlot) {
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
    stream: MediaStreamSlot,
}

struct AppSrcFeedCtx {
    api: GstApi,
    stream: MediaStreamSlot,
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
        let Some(stream) = ctx.stream.get() else {
            return;
        };
        let len = i64::try_from(stream.len()).unwrap_or(-1);
        drop(stream);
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
        let Some(stream) = ctx.stream.get() else {
            // SAFETY: `appsrc` is a live `GstAppSrc*`.
            let _flow = unsafe { (ctx.api.gst_app_src_end_of_stream)(appsrc) };
            return;
        };
        let total = stream.len();
        let pos = ctx.offset.load(Ordering::Acquire);
        if pos >= total {
            // SAFETY: `appsrc` is a live `GstAppSrc*`.
            let _flow = unsafe { (ctx.api.gst_app_src_end_of_stream)(appsrc) };
            return;
        }
        let want = appsrc_chunk_size(length);
        let remaining = usize::try_from(total - pos).unwrap_or(APPSRC_MAX_CHUNK);
        let mut buf = vec![0u8; want.min(remaining)];
        let read = match stream.read_at(pos, &mut buf) {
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
        let Some(stream) = ctx.stream.get() else {
            return 0;
        };
        if offset <= stream.len() {
            ctx.offset.store(offset, Ordering::Release);
            1
        } else {
            0
        }
    }))
    .unwrap_or(0)
}
