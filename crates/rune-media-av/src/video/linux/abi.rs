//! Runtime-loaded (`dlopen`) GStreamer 1.0, `gstapp`, `gstvideo`, GObject, and GLib C ABI
//! definitions and symbol table.
//!
//! No `libgstreamer-dev` headers or link-time shared libraries are required to compile Rune on
//! Linux. Libraries load lazily via `libc::dlopen(..., RTLD_LAZY | RTLD_LOCAL)` and stay resident
//! for process lifetime.

#![allow(unsafe_code)]

use super::state::format_missing_library_error;
use std::ffi::{CStr, c_char, c_int, c_uint, c_ulong, c_void};
use std::ptr;
use std::sync::OnceLock;

// Fundamental `GType` constants from `<gobject/gtype.h>` (`x << 2`).
pub(super) const G_TYPE_BOOLEAN: usize = 5 << 2;
pub(super) const G_TYPE_INT: usize = 6 << 2;
pub(super) const G_TYPE_DOUBLE: usize = 15 << 2;
pub(super) const G_TYPE_STRING: usize = 16 << 2;
pub(super) const G_SIGNAL_TYPE_STATIC_SCOPE: usize = 1 << 0;

// `GstFormat` (`<gst/gstformat.h>`).
pub(super) const GST_FORMAT_TIME: c_int = 3;

// `GstSeekFlags` (`<gst/gstevent.h>`).
pub(super) const GST_SEEK_FLAG_FLUSH: c_int = 1 << 0;
pub(super) const GST_SEEK_FLAG_ACCURATE: c_int = 1 << 1;
pub(super) const GST_SEEK_FLAG_KEY_UNIT: c_int = 1 << 2;

// `GstSeekType` (`<gst/gstevent.h>`).
pub(super) const GST_SEEK_TYPE_NONE: c_int = 0;
pub(super) const GST_SEEK_TYPE_SET: c_int = 1;

// `GstMapFlags` (`<gst/gstmemory.h>`).
pub(super) const GST_MAP_READ: c_int = 1 << 0;

// `GstAppStreamType` (`<gst/app/gstappsrc.h>`).
pub(super) const GST_APP_STREAM_TYPE_STREAM: c_int = 0;
pub(super) const GST_APP_STREAM_TYPE_RANDOM_ACCESS: c_int = 2;

// `GstMessageType` bitmasks (`<gst/gstmessage.h>`).
pub(super) const GST_MESSAGE_EOS: c_int = 1 << 0;
pub(super) const GST_MESSAGE_ERROR: c_int = 1 << 1;
pub(super) const GST_MESSAGE_TAG: c_int = 1 << 4;
pub(super) const GST_MESSAGE_BUFFERING: c_int = 1 << 5;
pub(super) const GST_MESSAGE_ELEMENT: c_int = 1 << 15;
pub(super) const GST_MESSAGE_DURATION_CHANGED: c_int = 1 << 18;
pub(super) const GST_MESSAGE_ASYNC_DONE: c_int = 1 << 21;

// `GstStreamType` (`<gst/gststreams.h>`).
pub(super) const GST_STREAM_TYPE_AUDIO: c_uint = 1 << 1;
pub(super) const GST_STREAM_TYPE_VIDEO: c_uint = 1 << 2;
pub(super) const GST_STREAM_FLAG_SELECT: c_uint = 1 << 1;

// `GstIteratorResult` (`<gst/gstiterator.h>`).
pub(super) const GST_ITERATOR_DONE: c_int = 0;
pub(super) const GST_ITERATOR_OK: c_int = 1;
pub(super) const GST_ITERATOR_RESYNC: c_int = 2;

/// `GstState` values (`<gst/gstelement.h>`).
#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GstState {
    Null = 1,
    Paused = 3,
    Playing = 4,
}

/// `GstStateChangeReturn` values (`<gst/gstelement.h>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GstStateChange {
    Failure,
    Success,
    Async,
    NoPreroll,
}

impl GstStateChange {
    pub(super) fn from_raw(raw: c_int) -> Self {
        match raw {
            1 => Self::Success,
            2 => Self::Async,
            3 => Self::NoPreroll,
            _ => Self::Failure,
        }
    }
}

#[repr(C)]
#[allow(dead_code)]
pub(super) struct GError {
    pub(super) domain: u32,
    pub(super) code: c_int,
    pub(super) message: *mut c_char,
}

#[repr(C)]
#[allow(dead_code)]
pub(super) struct GValue {
    pub(super) g_type: usize,
    pub(super) data: [u64; 2],
}

impl GValue {
    pub(super) const fn zeroed() -> Self {
        Self { g_type: 0, data: [0, 0] }
    }
}

/// Stable GLib 2.0 `GValueArray` C ABI layout passed to and returned from `autoplug-sort`.
#[repr(C)]
#[allow(dead_code)]
pub(super) struct GValueArray {
    pub(super) n_values: c_uint,
    pub(super) values: *mut GValue,
    pub(super) n_prealloced: c_uint,
}

#[repr(C)]
pub(super) struct GTypeClass {
    pub(super) g_type: usize,
}

#[repr(C)]
pub(super) struct GTypeInstance {
    pub(super) g_class: *mut c_void,
}

/// Stable GLib 2.0 `GSignalQuery` C ABI layout populated by `g_signal_query`.
#[repr(C)]
#[allow(dead_code)]
pub(super) struct GSignalQuery {
    pub(super) signal_id: c_uint,
    pub(super) signal_name: *const c_char,
    pub(super) itype: usize,
    pub(super) signal_flags: c_uint,
    pub(super) return_type: usize,
    pub(super) n_params: c_uint,
    pub(super) param_types: *const usize,
}

impl GSignalQuery {
    pub(super) const fn zeroed() -> Self {
        Self {
            signal_id: 0,
            signal_name: ptr::null(),
            itype: 0,
            signal_flags: 0,
            return_type: 0,
            n_params: 0,
            param_types: ptr::null(),
        }
    }
}

#[repr(C)]
#[allow(dead_code)]
pub(super) struct GstMiniObject {
    pub(super) g_type: usize,
    pub(super) refcount: c_int,
    pub(super) lockstate: c_int,
    pub(super) flags: c_uint,
    pub(super) copy: *const c_void,
    pub(super) dispose: *const c_void,
    pub(super) free: *const c_void,
    pub(super) priv_uint: c_uint,
    pub(super) priv_pointer: *mut c_void,
}

#[repr(C)]
#[allow(dead_code)]
pub(super) struct GstMessage {
    pub(super) mini_object: GstMiniObject,
    pub(super) msg_type: c_int,
    pub(super) timestamp: u64,
    pub(super) src: *mut c_void,
    pub(super) seqnum: u32,
}

#[repr(C)]
#[allow(dead_code)]
pub(super) struct GstBuffer {
    pub(super) mini_object: GstMiniObject,
    pub(super) pool: *mut c_void,
    pub(super) pts: u64,
    pub(super) dts: u64,
    pub(super) duration: u64,
    pub(super) offset: u64,
    pub(super) offset_end: u64,
}

#[repr(C)]
#[allow(dead_code)]
pub(super) struct GstMapInfo {
    pub(super) memory: *mut c_void,
    pub(super) flags: c_int,
    pub(super) data: *mut u8,
    pub(super) size: usize,
    pub(super) maxsize: usize,
    pub(super) user_data: [*mut c_void; 4],
    pub(super) gst_reserved: [*mut c_void; 4],
}

impl GstMapInfo {
    pub(super) const fn zeroed() -> Self {
        Self {
            memory: ptr::null_mut(),
            flags: 0,
            data: ptr::null_mut(),
            size: 0,
            maxsize: 0,
            user_data: [ptr::null_mut(); 4],
            gst_reserved: [ptr::null_mut(); 4],
        }
    }
}

#[repr(C)]
#[allow(dead_code)]
pub(super) struct GstMeta {
    pub(super) flags: c_int,
    pub(super) info: *const c_void,
}

#[repr(C)]
#[allow(dead_code)]
pub(super) struct GstVideoMeta {
    pub(super) meta: GstMeta,
    pub(super) buffer: *mut c_void,
    pub(super) flags: c_int,
    pub(super) format: c_int,
    pub(super) id: c_int,
    pub(super) width: c_uint,
    pub(super) height: c_uint,
    pub(super) n_planes: c_uint,
    pub(super) offset: [usize; 4],
    pub(super) stride: [c_int; 4],
}

/// Stable GStreamer 1.0 `GstAppSinkCallbacks` C ABI layout (`<gst/app/gstappsink.h>`).
///
/// `propose_allocation` occupies the fifth pointer slot (added in GStreamer 1.24, carved out of
/// `_gst_reserved[GST_PADDING]`, keeping total size fixed at 7 pointers across GStreamer 1.x).
#[repr(C)]
pub(super) struct GstAppSinkCallbacks {
    pub(super) eos: Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>,
    pub(super) new_preroll: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>,
    pub(super) new_sample: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>,
    pub(super) new_event: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>,
    pub(super) propose_allocation:
        Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> c_int>,
    pub(super) gst_reserved: [*mut c_void; 2],
}

const _: () = assert!(size_of::<GstAppSinkCallbacks>() == 7 * size_of::<*mut c_void>());

/// Resolved runtime function table across GLib, GObject, GStreamer, `gstapp`, and `gstvideo`.
#[derive(Clone, Copy)]
pub(crate) struct GstApi {
    // libglib-2.0.so.0
    pub(super) g_free: unsafe extern "C" fn(*mut c_void),
    pub(super) g_error_free: unsafe extern "C" fn(*mut GError),
    pub(super) g_list_append: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void>,
    pub(super) g_list_free: Option<unsafe extern "C" fn(*mut c_void)>,

    // libgobject-2.0.so.0
    pub(super) g_value_init: unsafe extern "C" fn(*mut GValue, usize) -> *mut GValue,
    pub(super) g_value_unset: unsafe extern "C" fn(*mut GValue),
    pub(super) g_value_set_boolean: unsafe extern "C" fn(*mut GValue, c_int),
    pub(super) g_value_set_int: unsafe extern "C" fn(*mut GValue, c_int),
    pub(super) g_value_set_double: unsafe extern "C" fn(*mut GValue, f64),
    pub(super) g_value_set_string: unsafe extern "C" fn(*mut GValue, *const c_char),
    pub(super) g_value_set_object: unsafe extern "C" fn(*mut GValue, *mut c_void),
    pub(super) g_value_set_boxed: unsafe extern "C" fn(*mut GValue, *const c_void),
    pub(super) g_value_get_int: unsafe extern "C" fn(*const GValue) -> c_int,
    pub(super) g_value_get_object: Option<unsafe extern "C" fn(*const GValue) -> *mut c_void>,
    pub(super) g_value_array_new: Option<unsafe extern "C" fn(c_uint) -> *mut GValueArray>,
    pub(super) g_value_array_get_nth:
        Option<unsafe extern "C" fn(*mut GValueArray, c_uint) -> *mut GValue>,
    pub(super) g_value_array_append:
        Option<unsafe extern "C" fn(*mut GValueArray, *const GValue) -> *mut GValueArray>,
    pub(super) g_object_set_property: unsafe extern "C" fn(*mut c_void, *const c_char, *const GValue),
    pub(super) g_object_get_property: unsafe extern "C" fn(*mut c_void, *const c_char, *mut GValue),
    pub(super) g_object_class_find_property:
        unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    pub(super) g_type_name: Option<unsafe extern "C" fn(usize) -> *const c_char>,
    pub(super) g_signal_lookup: Option<unsafe extern "C" fn(*const c_char, usize) -> c_uint>,
    pub(super) g_signal_query: Option<unsafe extern "C" fn(c_uint, *mut GSignalQuery)>,
    pub(super) g_signal_connect_data: unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        *const c_void,
        *mut c_void,
        *const c_void,
        c_uint,
    ) -> c_ulong,

    // libgstreamer-1.0.so.0
    pub(super) gst_init_check:
        unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char, *mut *mut GError) -> c_int,
    pub(super) gst_element_get_type: unsafe extern "C" fn() -> usize,
    pub(super) gst_structure_get_type: unsafe extern "C" fn() -> usize,
    pub(super) gst_element_factory_make:
        unsafe extern "C" fn(*const c_char, *const c_char) -> *mut c_void,
    pub(super) gst_element_factory_find: Option<unsafe extern "C" fn(*const c_char) -> *mut c_void>,
    pub(super) gst_element_factory_get_metadata:
        Option<unsafe extern "C" fn(*mut c_void, *const c_char) -> *const c_char>,
    pub(super) gst_element_factory_get_uri_type:
        Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    pub(super) gst_pipeline_new: Option<unsafe extern "C" fn(*const c_char) -> *mut c_void>,
    pub(super) gst_bin_add: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>,
    pub(super) gst_element_link: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>,
    pub(super) gst_object_ref: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
    pub(super) gst_object_ref_sink: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    pub(super) gst_object_unref: unsafe extern "C" fn(*mut c_void),
    pub(super) gst_mini_object_unref: unsafe extern "C" fn(*mut c_void),
    pub(super) gst_util_set_object_arg:
        unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char),
    pub(super) gst_element_set_state: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    pub(super) gst_element_get_state:
        Option<unsafe extern "C" fn(*mut c_void, *mut c_int, *mut c_int, u64) -> c_int>,
    pub(super) gst_element_send_event: Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>,
    pub(super) gst_element_seek:
        unsafe extern "C" fn(*mut c_void, f64, c_int, c_int, c_int, i64, c_int, i64) -> c_int,
    pub(super) gst_element_query_duration:
        unsafe extern "C" fn(*mut c_void, c_int, *mut i64) -> c_int,
    pub(super) gst_element_query_position:
        unsafe extern "C" fn(*mut c_void, c_int, *mut i64) -> c_int,
    pub(super) gst_element_get_bus: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    pub(super) gst_bus_pop: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    pub(super) gst_bus_timed_pop: unsafe extern "C" fn(*mut c_void, u64) -> *mut c_void,
    pub(super) gst_bus_set_flushing: Option<unsafe extern "C" fn(*mut c_void, c_int)>,
    pub(super) gst_event_new_flush_start: Option<unsafe extern "C" fn() -> *mut c_void>,
    pub(super) gst_bin_iterate_elements: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
    pub(super) gst_iterator_next:
        Option<unsafe extern "C" fn(*mut c_void, *mut GValue) -> c_int>,
    pub(super) gst_iterator_resync: Option<unsafe extern "C" fn(*mut c_void)>,
    pub(super) gst_iterator_free: Option<unsafe extern "C" fn(*mut c_void)>,
    pub(super) gst_message_parse_error:
        unsafe extern "C" fn(*mut c_void, *mut *mut GError, *mut *mut c_char),
    pub(super) gst_message_parse_tag:
        Option<unsafe extern "C" fn(*mut c_void, *mut *mut c_void)>,
    pub(super) gst_message_parse_buffering:
        Option<unsafe extern "C" fn(*mut c_void, *mut c_int)>,
    pub(super) gst_message_get_structure:
        Option<unsafe extern "C" fn(*mut c_void) -> *const c_void>,
    pub(super) gst_message_type_get_name: Option<unsafe extern "C" fn(c_int) -> *const c_char>,
    pub(super) gst_message_parse_stream_collection:
        Option<unsafe extern "C" fn(*mut c_void, *mut *mut c_void)>,
    pub(super) gst_stream_collection_get_size: Option<unsafe extern "C" fn(*mut c_void) -> c_uint>,
    pub(super) gst_stream_collection_get_stream:
        Option<unsafe extern "C" fn(*mut c_void, c_uint) -> *mut c_void>,
    pub(super) gst_stream_get_stream_type: Option<unsafe extern "C" fn(*mut c_void) -> c_uint>,
    pub(super) gst_stream_get_stream_id: Option<unsafe extern "C" fn(*mut c_void) -> *const c_char>,
    pub(super) gst_stream_get_stream_flags: Option<unsafe extern "C" fn(*mut c_void) -> c_uint>,
    pub(super) gst_stream_get_tags: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
    pub(super) gst_stream_get_caps: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
    pub(super) gst_tag_list_get_string:
        Option<unsafe extern "C" fn(*const c_void, *const c_char, *mut *mut c_char) -> c_int>,
    pub(super) gst_tag_list_get_uint:
        Option<unsafe extern "C" fn(*const c_void, *const c_char, *mut c_uint) -> c_int>,
    pub(super) gst_event_new_select_streams:
        Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
    pub(super) gst_caps_from_string: unsafe extern "C" fn(*const c_char) -> *mut c_void,
    pub(super) gst_caps_get_size: unsafe extern "C" fn(*const c_void) -> c_uint,
    pub(super) gst_caps_get_structure: unsafe extern "C" fn(*const c_void, c_uint) -> *const c_void,
    pub(super) gst_caps_get_features:
        Option<unsafe extern "C" fn(*const c_void, c_uint) -> *const c_void>,
    pub(super) gst_caps_features_contains:
        Option<unsafe extern "C" fn(*const c_void, *const c_char) -> c_int>,
    pub(super) gst_structure_new_empty: unsafe extern "C" fn(*const c_char) -> *mut c_void,
    pub(super) gst_structure_set_value:
        unsafe extern "C" fn(*mut c_void, *const c_char, *const GValue),
    pub(super) gst_structure_free: unsafe extern "C" fn(*mut c_void),
    pub(super) gst_structure_get_int:
        unsafe extern "C" fn(*const c_void, *const c_char, *mut c_int) -> c_int,
    pub(super) gst_structure_get_uint:
        Option<unsafe extern "C" fn(*const c_void, *const c_char, *mut c_uint) -> c_int>,
    pub(super) gst_structure_get_fraction:
        unsafe extern "C" fn(*const c_void, *const c_char, *mut c_int, *mut c_int) -> c_int,
    pub(super) gst_structure_get_name:
        Option<unsafe extern "C" fn(*const c_void) -> *const c_char>,
    pub(super) gst_structure_get_string:
        unsafe extern "C" fn(*const c_void, *const c_char) -> *const c_char,
    pub(super) gst_sample_get_buffer: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    pub(super) gst_sample_get_caps: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    pub(super) gst_buffer_new_allocate:
        unsafe extern "C" fn(*mut c_void, usize, *mut c_void) -> *mut c_void,
    pub(super) gst_buffer_fill:
        unsafe extern "C" fn(*mut c_void, usize, *const c_void, usize) -> usize,
    pub(super) gst_buffer_map: unsafe extern "C" fn(*mut c_void, *mut GstMapInfo, c_int) -> c_int,
    pub(super) gst_buffer_unmap: unsafe extern "C" fn(*mut c_void, *mut GstMapInfo),
    pub(super) gst_buffer_get_meta: unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void,
    pub(super) gst_buffer_n_memory: Option<unsafe extern "C" fn(*mut c_void) -> c_uint>,
    pub(super) gst_buffer_peek_memory:
        Option<unsafe extern "C" fn(*mut c_void, c_uint) -> *mut c_void>,
    pub(super) gst_buffer_find_memory: Option<
        unsafe extern "C" fn(
            *mut c_void,
            usize,
            usize,
            *mut c_uint,
            *mut c_uint,
            *mut usize,
        ) -> c_int,
    >,
    pub(super) gst_memory_get_sizes:
        Option<unsafe extern "C" fn(*mut c_void, *mut usize, *mut usize) -> usize>,
    pub(super) gst_object_get_name: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_char>,
    pub(super) gst_element_get_static_pad:
        Option<unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void>,
    pub(super) gst_event_new_reconfigure: Option<unsafe extern "C" fn() -> *mut c_void>,
    pub(super) gst_pad_push_event:
        Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>,
    pub(super) gst_pad_link:
        Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int>,
    pub(super) gst_pad_is_linked: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    pub(super) gst_pad_get_current_caps:
        Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
    pub(super) gst_pad_query_caps:
        Option<unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void>,
    pub(super) gst_query_parse_allocation:
        Option<unsafe extern "C" fn(*mut c_void, *mut *mut c_void, *mut c_int)>,
    pub(super) gst_query_add_allocation_meta:
        Option<unsafe extern "C" fn(*mut c_void, usize, *const c_void)>,

    // libgstapp-1.0.so.0
    pub(super) gst_app_sink_set_caps: unsafe extern "C" fn(*mut c_void, *const c_void),
    pub(super) gst_app_sink_set_drop: unsafe extern "C" fn(*mut c_void, c_int),
    pub(super) gst_app_sink_set_max_buffers: unsafe extern "C" fn(*mut c_void, c_uint),
    pub(super) gst_app_sink_set_emit_signals: unsafe extern "C" fn(*mut c_void, c_int),
    pub(super) gst_app_sink_set_callbacks: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *mut GstAppSinkCallbacks,
            *mut c_void,
            Option<unsafe extern "C" fn(*mut c_void)>,
        ),
    >,
    pub(super) gst_app_sink_try_pull_sample: unsafe extern "C" fn(*mut c_void, u64) -> *mut c_void,
    pub(super) gst_app_sink_try_pull_preroll: unsafe extern "C" fn(*mut c_void, u64) -> *mut c_void,
    pub(super) gst_app_src_set_size: unsafe extern "C" fn(*mut c_void, i64),
    pub(super) gst_app_src_set_stream_type: unsafe extern "C" fn(*mut c_void, c_int),
    pub(super) gst_app_src_push_buffer: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    pub(super) gst_app_src_end_of_stream: unsafe extern "C" fn(*mut c_void) -> c_int,

    // libgstvideo-1.0.so.0 (optional; falls back to default plane layouts when unavailable)
    pub(super) gst_video_meta_api_get_type: Option<unsafe extern "C" fn() -> usize>,

    // libgstallocators-1.0.so.0 (optional; falls back to system memory when unavailable)
    pub(super) gst_is_dmabuf_memory: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
    pub(super) gst_dmabuf_memory_get_fd: Option<unsafe extern "C" fn(*mut c_void) -> c_int>,
}

impl GstApi {
    /// Whether all optional GStreamer pipeline-graph construction symbols (`gst_pipeline_new`,
    /// `gst_element_factory_find`, `gst_bin_add`, `gst_element_link`) loaded cleanly.
    pub(crate) fn supports_pipeline_graph(&self) -> bool {
        self.gst_pipeline_new.is_some()
            && self.gst_element_factory_find.is_some()
            && self.gst_bin_add.is_some()
            && self.gst_element_link.is_some()
    }

    /// Whether all optional GStreamer dmabuf inspection symbols (`libgstallocators-1.0.so.0`,
    /// `libgstvideo-1.0.so.0`, and buffer/caps feature queries) loaded cleanly.
    pub(crate) fn supports_dmabuf(&self) -> bool {
        self.gst_is_dmabuf_memory.is_some()
            && self.gst_dmabuf_memory_get_fd.is_some()
            && self.gst_buffer_n_memory.is_some()
            && self.gst_buffer_peek_memory.is_some()
            && self.gst_buffer_find_memory.is_some()
            && self.gst_memory_get_sizes.is_some()
            && self.gst_caps_get_features.is_some()
            && self.gst_caps_features_contains.is_some()
            && self.gst_video_meta_api_get_type.is_some()
    }
}

static GST_API: OnceLock<Result<GstApi, String>> = OnceLock::new();

/// Loads and initializes GStreamer once per process via `dlopen`.
pub(crate) fn gst_api() -> Result<GstApi, String> {
    GST_API.get_or_init(load_and_init_api).clone()
}

/// Loads a shared library with `RTLD_LAZY | RTLD_LOCAL` for process lifetime (never `dlclose`d).
pub(super) fn dlopen_library(soname: &CStr) -> Result<*mut c_void, String> {
    // SAFETY: `soname` is NUL-terminated; `RTLD_LAZY | RTLD_LOCAL` avoids polluting the global
    // symbol table and returns NULL on failure without crashing.
    let handle = unsafe { libc::dlopen(soname.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
    if handle.is_null() {
        return Err(format_missing_library_error(&soname.to_string_lossy(), &last_dlerror()));
    }
    Ok(handle)
}

/// Resolves a required symbol from a live `dlopen` handle.
///
/// # Safety
/// `handle` must be non-null from [`dlopen_library`] and `F` must match `symbol`'s exact C ABI.
pub(super) unsafe fn dlsym_fn<F: Copy>(handle: *mut c_void, symbol: &CStr) -> Result<F, String> {
    debug_assert_eq!(size_of::<F>(), size_of::<*mut c_void>());
    // SAFETY: `handle` stays open for process lifetime and `symbol` is NUL-terminated.
    let ptr = unsafe { libc::dlsym(handle, symbol.as_ptr()) };
    if ptr.is_null() {
        return Err(format_missing_library_error(
            &symbol.to_string_lossy(),
            &format!("missing symbol: {}", last_dlerror()),
        ));
    }
    // SAFETY: caller guarantees `F` matches `symbol`'s ABI and `ptr` is non-null.
    Ok(unsafe { std::mem::transmute_copy(&ptr) })
}

/// Resolves an optional symbol from a live `dlopen` handle.
///
/// # Safety
/// Same requirements as [`dlsym_fn`].
unsafe fn dlsym_opt<F: Copy>(handle: *mut c_void, symbol: &CStr) -> Option<F> {
    debug_assert_eq!(size_of::<F>(), size_of::<*mut c_void>());
    // SAFETY: `handle` stays open for process lifetime and `symbol` is NUL-terminated.
    let ptr = unsafe { libc::dlsym(handle, symbol.as_ptr()) };
    if ptr.is_null() {
        return None;
    }
    // SAFETY: caller guarantees `F` matches `symbol`'s ABI and `ptr` is non-null.
    Some(unsafe { std::mem::transmute_copy(&ptr) })
}

#[cold]
#[inline(never)]
fn last_dlerror() -> String {
    // SAFETY: `dlerror` returns NULL or a thread-local NUL-terminated string.
    let ptr = unsafe { libc::dlerror() };
    if ptr.is_null() {
        "unknown dynamic loader error".to_owned()
    } else {
        // SAFETY: `ptr` is non-null and NUL-terminated for the duration of this read.
        unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned()
    }
}

fn load_and_init_api() -> Result<GstApi, String> {
    let glib = dlopen_library(c"libglib-2.0.so.0")?;
    let gobj = dlopen_library(c"libgobject-2.0.so.0")?;
    let gst = dlopen_library(c"libgstreamer-1.0.so.0")?;
    let gstapp = dlopen_library(c"libgstapp-1.0.so.0")?;
    let gstvideo = dlopen_library(c"libgstvideo-1.0.so.0").ok();
    let gstalloc = dlopen_library(c"libgstallocators-1.0.so.0").ok();

    // SAFETY: each handle was loaded from its matching soname above and every function pointer
    // signature matches the stable GLib 2.0 / GObject 2.0 / GStreamer 1.0 C ABI headers.
    let api = unsafe {
        GstApi {
            g_free: dlsym_fn(glib, c"g_free")?,
            g_error_free: dlsym_fn(glib, c"g_error_free")?,
            g_list_append: dlsym_opt(glib, c"g_list_append"),
            g_list_free: dlsym_opt(glib, c"g_list_free"),

            g_value_init: dlsym_fn(gobj, c"g_value_init")?,
            g_value_unset: dlsym_fn(gobj, c"g_value_unset")?,
            g_value_set_boolean: dlsym_fn(gobj, c"g_value_set_boolean")?,
            g_value_set_int: dlsym_fn(gobj, c"g_value_set_int")?,
            g_value_set_double: dlsym_fn(gobj, c"g_value_set_double")?,
            g_value_set_string: dlsym_fn(gobj, c"g_value_set_string")?,
            g_value_set_object: dlsym_fn(gobj, c"g_value_set_object")?,
            g_value_set_boxed: dlsym_fn(gobj, c"g_value_set_boxed")?,
            g_value_get_int: dlsym_fn(gobj, c"g_value_get_int")?,
            g_value_get_object: dlsym_opt(gobj, c"g_value_get_object"),
            g_value_array_new: dlsym_opt(gobj, c"g_value_array_new"),
            g_value_array_get_nth: dlsym_opt(gobj, c"g_value_array_get_nth"),
            g_value_array_append: dlsym_opt(gobj, c"g_value_array_append"),
            g_object_set_property: dlsym_fn(gobj, c"g_object_set_property")?,
            g_object_get_property: dlsym_fn(gobj, c"g_object_get_property")?,
            g_object_class_find_property: dlsym_fn(gobj, c"g_object_class_find_property")?,
            g_type_name: dlsym_opt(gobj, c"g_type_name"),
            g_signal_lookup: dlsym_opt(gobj, c"g_signal_lookup"),
            g_signal_query: dlsym_opt(gobj, c"g_signal_query"),
            g_signal_connect_data: dlsym_fn(gobj, c"g_signal_connect_data")?,

            gst_init_check: dlsym_fn(gst, c"gst_init_check")?,
            gst_element_get_type: dlsym_fn(gst, c"gst_element_get_type")?,
            gst_structure_get_type: dlsym_fn(gst, c"gst_structure_get_type")?,
            gst_element_factory_make: dlsym_fn(gst, c"gst_element_factory_make")?,
            gst_element_factory_find: dlsym_opt(gst, c"gst_element_factory_find"),
            gst_element_factory_get_metadata: dlsym_opt(gst, c"gst_element_factory_get_metadata"),
            gst_element_factory_get_uri_type: dlsym_opt(gst, c"gst_element_factory_get_uri_type"),
            gst_pipeline_new: dlsym_opt(gst, c"gst_pipeline_new"),
            gst_bin_add: dlsym_opt(gst, c"gst_bin_add"),
            gst_element_link: dlsym_opt(gst, c"gst_element_link"),
            gst_object_ref: dlsym_opt(gst, c"gst_object_ref"),
            gst_object_ref_sink: dlsym_fn(gst, c"gst_object_ref_sink")?,
            gst_object_unref: dlsym_fn(gst, c"gst_object_unref")?,
            gst_mini_object_unref: dlsym_fn(gst, c"gst_mini_object_unref")?,
            gst_util_set_object_arg: dlsym_fn(gst, c"gst_util_set_object_arg")?,
            gst_element_set_state: dlsym_fn(gst, c"gst_element_set_state")?,
            gst_element_get_state: dlsym_opt(gst, c"gst_element_get_state"),
            gst_element_send_event: dlsym_opt(gst, c"gst_element_send_event"),
            gst_element_seek: dlsym_fn(gst, c"gst_element_seek")?,
            gst_element_query_duration: dlsym_fn(gst, c"gst_element_query_duration")?,
            gst_element_query_position: dlsym_fn(gst, c"gst_element_query_position")?,
            gst_element_get_bus: dlsym_fn(gst, c"gst_element_get_bus")?,
            gst_bus_pop: dlsym_fn(gst, c"gst_bus_pop")?,
            gst_bus_timed_pop: dlsym_fn(gst, c"gst_bus_timed_pop")?,
            gst_bus_set_flushing: dlsym_opt(gst, c"gst_bus_set_flushing"),
            gst_event_new_flush_start: dlsym_opt(gst, c"gst_event_new_flush_start"),
            gst_bin_iterate_elements: dlsym_opt(gst, c"gst_bin_iterate_elements"),
            gst_iterator_next: dlsym_opt(gst, c"gst_iterator_next"),
            gst_iterator_resync: dlsym_opt(gst, c"gst_iterator_resync"),
            gst_iterator_free: dlsym_opt(gst, c"gst_iterator_free"),
            gst_message_parse_error: dlsym_fn(gst, c"gst_message_parse_error")?,
            gst_message_parse_tag: dlsym_opt(gst, c"gst_message_parse_tag"),
            gst_message_parse_buffering: dlsym_opt(gst, c"gst_message_parse_buffering"),
            gst_message_get_structure: dlsym_opt(gst, c"gst_message_get_structure"),
            gst_message_type_get_name: dlsym_opt(gst, c"gst_message_type_get_name"),
            gst_message_parse_stream_collection: dlsym_opt(gst, c"gst_message_parse_stream_collection"),
            gst_stream_collection_get_size: dlsym_opt(gst, c"gst_stream_collection_get_size"),
            gst_stream_collection_get_stream: dlsym_opt(gst, c"gst_stream_collection_get_stream"),
            gst_stream_get_stream_type: dlsym_opt(gst, c"gst_stream_get_stream_type"),
            gst_stream_get_stream_id: dlsym_opt(gst, c"gst_stream_get_stream_id"),
            gst_stream_get_stream_flags: dlsym_opt(gst, c"gst_stream_get_stream_flags"),
            gst_stream_get_tags: dlsym_opt(gst, c"gst_stream_get_tags"),
            gst_stream_get_caps: dlsym_opt(gst, c"gst_stream_get_caps"),
            gst_tag_list_get_string: dlsym_opt(gst, c"gst_tag_list_get_string"),
            gst_tag_list_get_uint: dlsym_opt(gst, c"gst_tag_list_get_uint"),
            gst_event_new_select_streams: dlsym_opt(gst, c"gst_event_new_select_streams"),
            gst_caps_from_string: dlsym_fn(gst, c"gst_caps_from_string")?,
            gst_caps_get_size: dlsym_fn(gst, c"gst_caps_get_size")?,
            gst_caps_get_structure: dlsym_fn(gst, c"gst_caps_get_structure")?,
            gst_caps_get_features: dlsym_opt(gst, c"gst_caps_get_features"),
            gst_caps_features_contains: dlsym_opt(gst, c"gst_caps_features_contains"),
            gst_structure_new_empty: dlsym_fn(gst, c"gst_structure_new_empty")?,
            gst_structure_set_value: dlsym_fn(gst, c"gst_structure_set_value")?,
            gst_structure_free: dlsym_fn(gst, c"gst_structure_free")?,
            gst_structure_get_int: dlsym_fn(gst, c"gst_structure_get_int")?,
            gst_structure_get_uint: dlsym_opt(gst, c"gst_structure_get_uint"),
            gst_structure_get_fraction: dlsym_fn(gst, c"gst_structure_get_fraction")?,
            gst_structure_get_name: dlsym_opt(gst, c"gst_structure_get_name"),
            gst_structure_get_string: dlsym_fn(gst, c"gst_structure_get_string")?,
            gst_sample_get_buffer: dlsym_fn(gst, c"gst_sample_get_buffer")?,
            gst_sample_get_caps: dlsym_fn(gst, c"gst_sample_get_caps")?,
            gst_buffer_new_allocate: dlsym_fn(gst, c"gst_buffer_new_allocate")?,
            gst_buffer_fill: dlsym_fn(gst, c"gst_buffer_fill")?,
            gst_buffer_map: dlsym_fn(gst, c"gst_buffer_map")?,
            gst_buffer_unmap: dlsym_fn(gst, c"gst_buffer_unmap")?,
            gst_buffer_get_meta: dlsym_fn(gst, c"gst_buffer_get_meta")?,
            gst_buffer_n_memory: dlsym_opt(gst, c"gst_buffer_n_memory"),
            gst_buffer_peek_memory: dlsym_opt(gst, c"gst_buffer_peek_memory"),
            gst_buffer_find_memory: dlsym_opt(gst, c"gst_buffer_find_memory"),
            gst_memory_get_sizes: dlsym_opt(gst, c"gst_memory_get_sizes"),
            gst_object_get_name: dlsym_opt(gst, c"gst_object_get_name"),
            gst_element_get_static_pad: dlsym_opt(gst, c"gst_element_get_static_pad"),
            gst_event_new_reconfigure: dlsym_opt(gst, c"gst_event_new_reconfigure"),
            gst_pad_push_event: dlsym_opt(gst, c"gst_pad_push_event"),
            gst_pad_link: dlsym_opt(gst, c"gst_pad_link"),
            gst_pad_is_linked: dlsym_opt(gst, c"gst_pad_is_linked"),
            gst_pad_get_current_caps: dlsym_opt(gst, c"gst_pad_get_current_caps"),
            gst_pad_query_caps: dlsym_opt(gst, c"gst_pad_query_caps"),
            gst_query_parse_allocation: dlsym_opt(gst, c"gst_query_parse_allocation"),
            gst_query_add_allocation_meta: dlsym_opt(gst, c"gst_query_add_allocation_meta"),

            gst_app_sink_set_caps: dlsym_fn(gstapp, c"gst_app_sink_set_caps")?,
            gst_app_sink_set_drop: dlsym_fn(gstapp, c"gst_app_sink_set_drop")?,
            gst_app_sink_set_max_buffers: dlsym_fn(gstapp, c"gst_app_sink_set_max_buffers")?,
            gst_app_sink_set_emit_signals: dlsym_fn(gstapp, c"gst_app_sink_set_emit_signals")?,
            gst_app_sink_set_callbacks: dlsym_opt(gstapp, c"gst_app_sink_set_callbacks"),
            gst_app_sink_try_pull_sample: dlsym_fn(gstapp, c"gst_app_sink_try_pull_sample")?,
            gst_app_sink_try_pull_preroll: dlsym_fn(gstapp, c"gst_app_sink_try_pull_preroll")?,
            gst_app_src_set_size: dlsym_fn(gstapp, c"gst_app_src_set_size")?,
            gst_app_src_set_stream_type: dlsym_fn(gstapp, c"gst_app_src_set_stream_type")?,
            gst_app_src_push_buffer: dlsym_fn(gstapp, c"gst_app_src_push_buffer")?,
            gst_app_src_end_of_stream: dlsym_fn(gstapp, c"gst_app_src_end_of_stream")?,

            gst_video_meta_api_get_type: match gstvideo {
                Some(h) => dlsym_opt(h, c"gst_video_meta_api_get_type"),
                None => None,
            },

            gst_is_dmabuf_memory: match gstalloc {
                Some(h) => dlsym_opt(h, c"gst_is_dmabuf_memory"),
                None => None,
            },
            gst_dmabuf_memory_get_fd: match gstalloc {
                Some(h) => dlsym_opt(h, c"gst_dmabuf_memory_get_fd"),
                None => None,
            },
        }
    };

    let mut err: *mut GError = ptr::null_mut();
    // SAFETY: `gst_init_check` accepts NULL argc/argv and populates `err` on failure; called once
    // inside `GST_API`'s `OnceLock`.
    let ok = unsafe { (api.gst_init_check)(ptr::null_mut(), ptr::null_mut(), &mut err) };
    if ok == 0 {
        let msg = take_gerror(api, err);
        return Err(format!("GStreamer initialization failed: {msg}"));
    }
    if !err.is_null() {
        // SAFETY: `err` was allocated by GLib and is freed once.
        unsafe { (api.g_error_free)(err) };
    }
    Ok(api)
}

#[cold]
#[inline(never)]
pub(super) fn take_gerror(api: GstApi, err: *mut GError) -> String {
    if err.is_null() {
        return "unknown GStreamer error".to_owned();
    }
    // SAFETY: `err` is a non-null `GError` allocated by GLib; `message` is NUL-terminated when
    // non-null, and `g_error_free` frees the error after copying the string.
    unsafe {
        let m = (*err).message;
        let text = if m.is_null() {
            "unknown GStreamer error".to_owned()
        } else {
            CStr::from_ptr(m).to_string_lossy().into_owned()
        };
        (api.g_error_free)(err);
        text
    }
}

pub(super) fn has_property(api: GstApi, obj: *mut c_void, name: &CStr) -> bool {
    if obj.is_null() {
        return false;
    }
    // SAFETY: `obj` is a live `GObject*`; its first word is `GTypeInstance.g_class`
    // (`GObjectClass*`), which `g_object_class_find_property` inspects without mutating.
    unsafe {
        let klass = (*(obj as *const GTypeInstance)).g_class;
        !klass.is_null() && !(api.g_object_class_find_property)(klass, name.as_ptr()).is_null()
    }
}