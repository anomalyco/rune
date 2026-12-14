//! Zero-copy GStreamer dmabuf plane extraction, `appsink` system-memory downgrade/reconfiguration,
//! and per-pipeline `autoplug-sort` render-GPU decoder ordering.

use crate::native_surface::linux::{
    DRM_FORMAT_MOD_INVALID, Dmabuf, DmabufBuffer, DmabufPlane, RenderGpuInfo,
};
use crate::video::linux::abi::{GTypeClass, GTypeInstance, GValueArray, GstApi, GstVideoMeta};
use crate::video::linux::caps::{DrmFormatCaps, NegotiatedCaps, VIDEO_APPSINK_CAPS};
use crate::video::linux::gpu::{prefers_custom_decoder_order, sort_decoder_factory_indices};
use std::ffi::{CStr, CString, c_int, c_uint, c_void};
use std::os::fd::{FromRawFd, OwnedFd};
use std::ptr;
use std::sync::Arc;

const MAX_DMABUF_PLANES: usize = 4;

/// Resolves the `GstVideoMeta` attached to `buf_ptr`, equivalent to GStreamer's C macro
/// `gst_buffer_get_video_meta(buf)`. Returns NULL if `libgstvideo-1.0.so.0` is unavailable or the
/// buffer carries no `GstVideoMeta`.
pub(super) fn buffer_get_video_meta(api: GstApi, buf_ptr: *mut c_void) -> *const GstVideoMeta {
    let Some(video_meta_api_get_type) = api.gst_video_meta_api_get_type else {
        return ptr::null();
    };
    // SAFETY: `gst_video_meta_api_get_type` returns `GST_VIDEO_META_API_TYPE`, and `buf_ptr` is a
    // live `GstBuffer*`; `gst_buffer_get_meta` returns NULL or a borrowed `GstVideoMeta*`.
    unsafe {
        let api_type = video_meta_api_get_type();
        if api_type == 0 {
            ptr::null()
        } else {
            (api.gst_buffer_get_meta)(buf_ptr, api_type).cast::<GstVideoMeta>().cast_const()
        }
    }
}

/// Attempts to wrap `buf_ptr`'s dmabuf planes into a Rune [`Dmabuf`] without mapping or copying
/// pixels on the CPU.
///
/// Returns `None` if any required dmabuf symbol is absent, `drm` carries an invalid/unadvertised
/// modifier, `GstVideoMeta` is missing or out of range, any plane's `GstMemory` is not a dmabuf,
/// `fcntl(F_DUPFD_CLOEXEC)` fails, or [`DmabufBuffer::from_planes`] rejects the plane layout.
pub(super) fn try_extract_dmabuf(
    api: GstApi,
    buf_ptr: *mut c_void,
    caps: &NegotiatedCaps,
    drm: DrmFormatCaps,
    allowed_formats: &[(u32, u64)],
) -> Option<Dmabuf> {
    if drm.modifier == DRM_FORMAT_MOD_INVALID
        || caps.width == 0
        || caps.height == 0
        || !allowed_formats.contains(&(drm.fourcc, drm.modifier))
    {
        return None;
    }

    let (
        Some(is_dmabuf_memory),
        Some(dmabuf_get_fd),
        Some(buffer_n_memory),
        Some(buffer_peek_memory),
        Some(buffer_find_memory),
        Some(memory_get_sizes),
    ) = (
        api.gst_is_dmabuf_memory,
        api.gst_dmabuf_memory_get_fd,
        api.gst_buffer_n_memory,
        api.gst_buffer_peek_memory,
        api.gst_buffer_find_memory,
        api.gst_memory_get_sizes,
    )
    else {
        return None;
    };

    let meta = buffer_get_video_meta(api, buf_ptr);
    if meta.is_null() {
        return None;
    }
    // SAFETY: `meta` is a non-null `GstVideoMeta*` borrowed from live `buf_ptr`.
    let (n_planes, offsets, strides) =
        unsafe { ((*meta).n_planes as usize, (*meta).offset, (*meta).stride) };
    if n_planes == 0 || n_planes > MAX_DMABUF_PLANES {
        return None;
    }

    // SAFETY: `buf_ptr` is a live `GstBuffer*`.
    let n_mem = unsafe { buffer_n_memory(buf_ptr) };
    if n_mem == 0 {
        return None;
    }

    let mut planes = Vec::with_capacity(n_planes);
    for i in 0..n_planes {
        let stride = u32::try_from(strides[i]).ok()?;
        let mut mem_idx: c_uint = 0;
        let mut mem_len: c_uint = 0;
        let mut skip: usize = 0;
        // SAFETY: `buf_ptr` is a live `GstBuffer*`; queries the `GstMemory` block containing
        // plane `i`'s starting byte offset.
        let found = unsafe {
            buffer_find_memory(buf_ptr, offsets[i], 1, &mut mem_idx, &mut mem_len, &mut skip)
        };
        if found == 0 || mem_len == 0 || mem_idx >= n_mem {
            return None;
        }
        // SAFETY: `mem_idx < n_mem`; returned `GstMemory*` is borrowed from `buf_ptr`.
        let mem = unsafe { buffer_peek_memory(buf_ptr, mem_idx) };
        if mem.is_null() {
            return None;
        }
        // SAFETY: `mem` is a live `GstMemory*`.
        if unsafe { is_dmabuf_memory(mem) } == 0 {
            return None;
        }
        // SAFETY: `mem` was verified to be dmabuf memory above.
        let raw_fd = unsafe { dmabuf_get_fd(mem) };
        if raw_fd < 0 {
            return None;
        }
        let mut mem_offset: usize = 0;
        // SAFETY: `mem` is a live `GstMemory*`; writes the slice offset within the backing fd.
        let _mem_size = unsafe { memory_get_sizes(mem, &mut mem_offset, ptr::null_mut()) };
        let fd_offset = mem_offset.checked_add(skip)?;
        let offset = u32::try_from(fd_offset).ok()?;

        let min_fd: c_int = 0;
        // SAFETY: `raw_fd` is a live dmabuf descriptor owned by `mem`; `F_DUPFD_CLOEXEC` creates
        // an independent descriptor we wrap immediately in `OwnedFd` so early returns never leak.
        let dup_fd = unsafe { libc::fcntl(raw_fd, libc::F_DUPFD_CLOEXEC, min_fd) };
        if dup_fd < 0 {
            return None;
        }
        // SAFETY: `dup_fd >= 0` is a freshly duplicated file descriptor owned exclusively by us.
        let fd = unsafe { OwnedFd::from_raw_fd(dup_fd) };
        planes.push(DmabufPlane { fd, offset, stride, modifier: drm.modifier });
    }

    let buffer =
        Arc::new(DmabufBuffer::from_planes(planes, [caps.width, caps.height], drm.fourcc).ok()?);
    Some(Dmabuf::new(buffer).with_color(caps.color).with_full_range(caps.full_range))
}

/// Switches a live `appsink` element onto system-memory-only [`VIDEO_APPSINK_CAPS`] and sends an
/// upstream `GST_EVENT_RECONFIGURE` event on its `"sink"` pad so upstream renegotiates onto linear
/// system-memory buffers without failing playback.
pub(super) fn appsink_downgrade_to_system_memory(api: GstApi, sink_ptr: *mut c_void) {
    if sink_ptr.is_null() {
        return;
    }
    let Ok(c_caps) = CString::new(VIDEO_APPSINK_CAPS) else {
        return;
    };
    // SAFETY: `c_caps` is NUL-terminated; returned `GstCaps*` is owned until unreffed below.
    let caps_ptr = unsafe { (api.gst_caps_from_string)(c_caps.as_ptr()) };
    if !caps_ptr.is_null() {
        // SAFETY: `sink_ptr` is a live `GstAppSink*` and `caps_ptr` is a live `GstCaps*`.
        unsafe {
            (api.gst_app_sink_set_caps)(sink_ptr, caps_ptr.cast_const());
            (api.gst_mini_object_unref)(caps_ptr);
        }
    }
    let (Some(get_static_pad), Some(new_reconfigure), Some(push_event)) = (
        api.gst_element_get_static_pad,
        api.gst_event_new_reconfigure,
        api.gst_pad_push_event,
    ) else {
        return;
    };
    // SAFETY: `sink_ptr` is a live `GstAppSink*`; `"sink"` is its static sink pad (transfer-full).
    let pad = unsafe { get_static_pad(sink_ptr, c"sink".as_ptr()) };
    if pad.is_null() {
        return;
    }
    // SAFETY: `gst_event_new_reconfigure` returns a fresh transfer-full `GstEvent*`, which
    // `gst_pad_push_event` consumes while pushing upstream from `appsink`'s sink pad.
    unsafe {
        let ev = new_reconfigure();
        if !ev.is_null() {
            let _pushed = push_event(pad, ev);
        }
        (api.gst_object_unref)(pad);
    }
}

struct AutoplugSortCtx {
    api: GstApi,
    gpu: RenderGpuInfo,
}

unsafe extern "C" fn drop_boxed<T>(data: *mut c_void, _closure: *mut c_void) {
    if !data.is_null() {
        // SAFETY: `data` was allocated with `Box::into_raw` and GLib invokes `GClosureNotify` once.
        drop(unsafe { Box::from_raw(data.cast::<T>()) });
    }
}

unsafe fn g_type_from_instance(obj: *mut c_void) -> usize {
    if obj.is_null() {
        return 0;
    }
    // SAFETY: `obj` is a live `GObject*`; its first word is `GTypeInstance.g_class` whose first
    // word is `GTypeClass.g_type` (`G_TYPE_FROM_INSTANCE` in `<gobject/gtype.h>`).
    let klass = unsafe { (*(obj as *const GTypeInstance)).g_class.cast::<GTypeClass>() };
    if klass.is_null() {
        0
    } else {
        // SAFETY: `klass` is a non-null `GTypeClass*` owned by GLib's type registry.
        unsafe { (*klass).g_type }
    }
}

fn has_autoplug_sort_signal(api: GstApi, obj: *mut c_void) -> bool {
    let Some(signal_lookup) = api.g_signal_lookup else {
        return false;
    };
    // SAFETY: `obj` is checked for null inside `g_type_from_instance`.
    let g_type = unsafe { g_type_from_instance(obj) };
    if g_type == 0 {
        return false;
    }
    // SAFETY: `g_type` is a valid GLib `GType` and signal name is NUL-terminated.
    unsafe { signal_lookup(c"autoplug-sort".as_ptr(), g_type) != 0 }
}

/// Connects per-pipeline `autoplug-sort` handling on `playbin_ptr` (via `deep-element-added` onto
/// dynamically created `uridecodebin` / `decodebin` children) so candidate decoders are ordered for
/// `gpu` strictly within THIS pipeline instance without mutating process-global `GstRegistry` ranks.
pub(super) fn connect_gpu_decoder_sort(api: GstApi, playbin_ptr: *mut c_void, gpu: RenderGpuInfo) {
    if playbin_ptr.is_null() || !prefers_custom_decoder_order(Some(&gpu)) {
        return;
    }
    if api.g_signal_lookup.is_none()
        || api.g_value_get_object.is_none()
        || api.g_value_array_new.is_none()
        || api.g_value_array_get_nth.is_none()
        || api.g_value_array_append.is_none()
        || api.gst_object_get_name.is_none()
    {
        return;
    }

    let ctx = Box::into_raw(Box::new(AutoplugSortCtx { api, gpu }));
    let handler: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void) =
        on_deep_element_added;
    let destroy: unsafe extern "C" fn(*mut c_void, *mut c_void) = drop_boxed::<AutoplugSortCtx>;
    // SAFETY: `playbin_ptr` is a live `GstBin*` (`playbin`/`playbin3`); `destroy` frees `ctx` on
    // signal disconnect or object finalize.
    let id = unsafe {
        (api.g_signal_connect_data)(
            playbin_ptr,
            c"deep-element-added".as_ptr(),
            handler as *const c_void,
            ctx.cast::<c_void>(),
            destroy as *const c_void,
            0,
        )
    };
    if id == 0 {
        // SAFETY: connection failed, so GLib will not invoke `destroy`.
        drop(unsafe { Box::from_raw(ctx) });
    }
}

unsafe extern "C" fn on_deep_element_added(
    _bin: *mut c_void,
    sub_bin: *mut c_void,
    element: *mut c_void,
    user_data: *mut c_void,
) {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if element.is_null() || user_data.is_null() {
            return;
        }
        // SAFETY: `user_data` points to a live `AutoplugSortCtx` owned by the signal closure.
        let ctx = unsafe { &*user_data.cast::<AutoplugSortCtx>() };
        if !has_autoplug_sort_signal(ctx.api, element) {
            return;
        }
        // When `uridecodebin` (`sub_bin`) creates its child `decodebin` (`element`), `uridecodebin`
        // already proxies `decodebin::autoplug-sort` to `uridecodebin::autoplug-sort`. Skip the
        // nested child so our sorter connects once per decodebin hierarchy.
        if !sub_bin.is_null() && has_autoplug_sort_signal(ctx.api, sub_bin) {
            return;
        }

        let child_ctx =
            Box::into_raw(Box::new(AutoplugSortCtx { api: ctx.api, gpu: ctx.gpu.clone() }));
        let handler: unsafe extern "C" fn(
            *mut c_void,
            *mut c_void,
            *mut c_void,
            *mut GValueArray,
            *mut c_void,
        ) -> *mut GValueArray = on_autoplug_sort;
        let destroy: unsafe extern "C" fn(*mut c_void, *mut c_void) =
            drop_boxed::<AutoplugSortCtx>;
        // SAFETY: `element` was verified above to expose `autoplug-sort`; `destroy` frees
        // `child_ctx` when `element` finalizes.
        let id = unsafe {
            (ctx.api.g_signal_connect_data)(
                element,
                c"autoplug-sort".as_ptr(),
                handler as *const c_void,
                child_ctx.cast::<c_void>(),
                destroy as *const c_void,
                0,
            )
        };
        if id == 0 {
            // SAFETY: connection failed, so GLib will not invoke `destroy`.
            drop(unsafe { Box::from_raw(child_ctx) });
        }
    }))
    .ok();
}

unsafe extern "C" fn on_autoplug_sort(
    _bin: *mut c_void,
    _pad: *mut c_void,
    _caps: *mut c_void,
    factories: *mut GValueArray,
    user_data: *mut c_void,
) -> *mut GValueArray {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if factories.is_null() || user_data.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: `user_data` points to a live `AutoplugSortCtx` owned by the signal closure.
        let ctx = unsafe { &*user_data.cast::<AutoplugSortCtx>() };
        let (
            Some(value_get_object),
            Some(value_array_new),
            Some(value_array_get_nth),
            Some(value_array_append),
            Some(object_get_name),
        ) = (
            ctx.api.g_value_get_object,
            ctx.api.g_value_array_new,
            ctx.api.g_value_array_get_nth,
            ctx.api.g_value_array_append,
            ctx.api.gst_object_get_name,
        )
        else {
            return ptr::null_mut();
        };

        // SAFETY: `factories` is a live `GValueArray*` matching GLib 2.0's public struct layout.
        let n = unsafe { (*factories).n_values };
        if n < 2 {
            return ptr::null_mut();
        }

        let mut owned_names: Vec<Option<String>> = Vec::with_capacity(n as usize);
        for i in 0..n {
            // SAFETY: `i < n`; `g_value_array_get_nth` returns a borrowed `GValue*`.
            let val = unsafe { value_array_get_nth(factories, i) };
            if val.is_null() {
                owned_names.push(None);
                continue;
            }
            // SAFETY: `factories` elements are `G_TYPE_OBJECT` (`GstElementFactory*`).
            let factory = unsafe { value_get_object(val.cast_const()) };
            if factory.is_null() {
                owned_names.push(None);
                continue;
            }
            // SAFETY: `factory` is a live `GstObject*`; `gst_object_get_name` allocates a string
            // freed immediately via `g_free`.
            let name_ptr = unsafe { object_get_name(factory) };
            if name_ptr.is_null() {
                owned_names.push(None);
                continue;
            }
            // SAFETY: `name_ptr` is non-null and NUL-terminated until `g_free` runs below.
            let name = unsafe { CStr::from_ptr(name_ptr) }.to_str().ok().map(str::to_owned);
            // SAFETY: `name_ptr` was allocated by `gst_object_get_name`.
            unsafe { (ctx.api.g_free)(name_ptr.cast::<c_void>()) };
            owned_names.push(name);
        }

        let name_refs: Vec<Option<&str>> = owned_names.iter().map(Option::as_deref).collect();
        let Some(order) = sort_decoder_factory_indices(&name_refs, Some(&ctx.gpu)) else {
            return ptr::null_mut();
        };

        let Ok(out_len) = c_uint::try_from(order.len()) else {
            return ptr::null_mut();
        };
        // SAFETY: allocates a new transfer-full `GValueArray*` returned to `autoplug-sort`.
        let mut out = unsafe { value_array_new(out_len) };
        if out.is_null() {
            return ptr::null_mut();
        }
        for idx in order {
            let Ok(ci) = c_uint::try_from(idx) else {
                continue;
            };
            // SAFETY: `ci < n`; copies the borrowed `GValue` (ref'ing the factory) into `out`.
            let val = unsafe { value_array_get_nth(factories, ci) };
            if !val.is_null() {
                // SAFETY: `out` is a live `GValueArray*` and `val` is a valid initialized `GValue`.
                out = unsafe { value_array_append(out, val.cast_const()) };
            }
        }
        out
    }))
    .unwrap_or(ptr::null_mut())
}
