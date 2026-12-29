//! Per-pipeline `autoplug-select` restriction for `appsrc://` in-memory byte streams.
//!
//! Blocks network-fetching, adaptive-streaming, playlist, SDP, file, source, and `GstURIHandler`
//! element factories on `GstURIDecodeBin` / `GstDecodeBin` / `GstParseBin` without mutating
//! process-global `GstRegistry` ranks.

use super::dmabuf::{
    drop_boxed, for_each_existing_child, g_type_from_instance, g_type_name_str, has_signal,
};
use crate::video::linux::abi::{G_SIGNAL_TYPE_STATIC_SCOPE, G_TYPE_INT, GSignalQuery, GstApi};
use crate::video::linux::autoplug::{
    AUTOPLUG_SELECT_SKIP, appsrc_autoplug_select_decision, is_forbidden_appsrc_bin_type_name,
};
use crate::video::linux::gpu::is_autoplug_continue_type_name;
use crate::video::linux::lifecycle::MediaStreamSlot;
use std::ffi::{CStr, c_int, c_void};

struct RestrictBinCtx {
    api: GstApi,
    slot: MediaStreamSlot,
}

struct RestrictCtx {
    api: GstApi,
}

struct GStrGuard {
    g_free: unsafe extern "C" fn(*mut c_void),
    ptr: *mut c_void,
}

impl Drop for GStrGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` was allocated by GLib (`gst_object_get_name`) and is freed once.
            unsafe { (self.g_free)(self.ptr) };
        }
    }
}

fn has_verified_autoplug_select(api: GstApi, obj: *mut c_void) -> bool {
    let (Some(signal_lookup), Some(signal_query)) = (api.g_signal_lookup, api.g_signal_query)
    else {
        return false;
    };
    // SAFETY: `obj` is checked for null inside `g_type_from_instance`.
    let g_type = unsafe { g_type_from_instance(obj) };
    if !g_type_name_str(api, g_type).is_some_and(is_autoplug_continue_type_name) {
        return false;
    }
    // SAFETY: `g_type` is a valid GLib `GType` and `"autoplug-select"` is NUL-terminated.
    let signal_id = unsafe { signal_lookup(c"autoplug-select".as_ptr(), g_type) };
    if signal_id == 0 {
        return false;
    }
    let mut query = GSignalQuery::zeroed();
    // SAFETY: `signal_id` is non-zero and `query` is a valid writable `GSignalQuery`.
    unsafe { signal_query(signal_id, &mut query) };
    if query.signal_id != signal_id || query.n_params != 3 || query.param_types.is_null() {
        return false;
    }
    let ret = query.return_type & !G_SIGNAL_TYPE_STATIC_SCOPE;
    if ret != G_TYPE_INT && g_type_name_str(api, ret) != Some("GstAutoplugSelectResult") {
        return false;
    }
    // SAFETY: `query.param_types` is non-null and holds `query.n_params == 3` `GType` entries.
    let params = unsafe { std::slice::from_raw_parts(query.param_types, 3) };
    let p0 = params[0] & !G_SIGNAL_TYPE_STATIC_SCOPE;
    let p1 = params[1] & !G_SIGNAL_TYPE_STATIC_SCOPE;
    let p2 = params[2] & !G_SIGNAL_TYPE_STATIC_SCOPE;
    g_type_name_str(api, p0) == Some("GstPad")
        && g_type_name_str(api, p1) == Some("GstCaps")
        && g_type_name_str(api, p2) == Some("GstElementFactory")
}

/// # Safety
/// `element` must be a live `GObject*` (`GstElement*`) for the duration of this call.
unsafe fn attach_restrict_hook(api: GstApi, element: *mut c_void) -> bool {
    if !has_verified_autoplug_select(api, element) {
        return false;
    }
    let ctx = Box::into_raw(Box::new(RestrictCtx { api }));
    let handler: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        *const c_void,
        *mut c_void,
        *mut c_void,
    ) -> c_int = on_appsrc_autoplug_select;
    let destroy: unsafe extern "C" fn(*mut c_void, *mut c_void) = drop_boxed::<RestrictCtx>;
    // SAFETY: `element`'s GType and `autoplug-select` signature were verified above as
    // `GstAutoplugSelectResult(GstElement*, GstPad*, GstCaps*, GstElementFactory*, gpointer)`;
    // `destroy` frees `ctx` once on disconnect or finalize.
    let id = unsafe {
        (api.g_signal_connect_data)(
            element,
            c"autoplug-select".as_ptr(),
            handler as *const c_void,
            ctx.cast::<c_void>(),
            destroy as *const c_void,
            0,
        )
    };
    if id == 0 {
        // SAFETY: connection failed, so GLib will not invoke `destroy`.
        drop(unsafe { Box::from_raw(ctx) });
        return false;
    }
    true
}

/// Installs a fail-closed per-pipeline `autoplug-select` filter on `playbin_ptr` (must be a
/// `playbin` in `GST_STATE_NULL`, before setting `uri` to `appsrc://`).
///
/// Returns `false` if any required GLib/GStreamer introspection symbol is missing, a pre-existing
/// decodebin child cannot be guarded, or `deep-element-added` fails to connect. If a dynamically
/// added decodebin later cannot be guarded (or is an unsupported `playbin3`-style bin), `slot` is
/// cleared immediately so `appsrc` cannot feed bytes into an unrestricted bin.
pub(super) fn connect_restrict_appsrc_autoplug(
    api: GstApi,
    playbin_ptr: *mut c_void,
    slot: MediaStreamSlot,
) -> bool {
    if playbin_ptr.is_null()
        || api.g_signal_lookup.is_none()
        || api.g_signal_query.is_none()
        || api.g_type_name.is_none()
        || api.gst_object_get_name.is_none()
        || api.gst_structure_get_name.is_none()
        || api.gst_element_factory_get_metadata.is_none()
        || api.gst_element_factory_get_uri_type.is_none()
        || !has_signal(api, playbin_ptr, c"deep-element-added")
    {
        return false;
    }

    // Guard `playbin_ptr` itself when called directly on a `uridecodebin` (for example in a
    // paired pipeline), and reject `playbin3`-style bins immediately.
    // SAFETY: `playbin_ptr` is a non-null, live `GstBin*` in `GST_STATE_NULL`.
    let self_ok = unsafe {
        let g_type = g_type_from_instance(playbin_ptr);
        g_type_name_str(api, g_type).is_some_and(|type_name| {
            !is_forbidden_appsrc_bin_type_name(type_name)
                && (!is_autoplug_continue_type_name(type_name)
                    || attach_restrict_hook(api, playbin_ptr))
        })
    };
    if !self_ok {
        return false;
    }

    let mut existing_ok = true;
    // SAFETY: `playbin_ptr` is a freshly constructed `GstBin*` in `GST_STATE_NULL`; each `child`
    // passed to the closure is a live ref-counted `GstElement*` held alive for the callback.
    unsafe {
        for_each_existing_child(api, playbin_ptr, |child| {
            let g_type = g_type_from_instance(child);
            let Some(type_name) = g_type_name_str(api, g_type) else {
                existing_ok = false;
                return;
            };
            if is_forbidden_appsrc_bin_type_name(type_name)
                || (is_autoplug_continue_type_name(type_name) && !attach_restrict_hook(api, child))
            {
                existing_ok = false;
            }
        });
    }
    if !existing_ok {
        return false;
    }

    let ctx = Box::into_raw(Box::new(RestrictBinCtx { api, slot }));
    let handler: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void) =
        on_restrict_deep_element_added;
    let destroy: unsafe extern "C" fn(*mut c_void, *mut c_void) = drop_boxed::<RestrictBinCtx>;
    // SAFETY: `playbin_ptr` is a live `GstBin*` verified to expose `deep-element-added` with
    // signature `void(GstBin*, GstBin*, GstElement*, gpointer)`; `destroy` frees `ctx` once.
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
        return false;
    }
    true
}

unsafe extern "C" fn on_restrict_deep_element_added(
    _bin: *mut c_void,
    _sub_bin: *mut c_void,
    element: *mut c_void,
    user_data: *mut c_void,
) {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if element.is_null() || user_data.is_null() {
            return;
        }
        // SAFETY: `user_data` points to a live `RestrictBinCtx` owned by the signal closure.
        let ctx = unsafe { &*user_data.cast::<RestrictBinCtx>() };
        // SAFETY: `element` is a non-null live `GstElement*` passed by `deep-element-added`.
        let g_type = unsafe { g_type_from_instance(element) };
        let Some(type_name) = g_type_name_str(ctx.api, g_type) else {
            ctx.slot.clear();
            return;
        };
        if is_forbidden_appsrc_bin_type_name(type_name) {
            ctx.slot.clear();
            return;
        }
        if is_autoplug_continue_type_name(type_name) {
            // SAFETY: `element` is a live `GstElement*` matching an autoplugging bin `GType`.
            let attached = unsafe { attach_restrict_hook(ctx.api, element) };
            if !attached {
                ctx.slot.clear();
            }
        }
    }))
    .ok();
}

unsafe extern "C" fn on_appsrc_autoplug_select(
    _bin: *mut c_void,
    _pad: *mut c_void,
    caps: *const c_void,
    factory: *mut c_void,
    user_data: *mut c_void,
) -> c_int {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if caps.is_null() || factory.is_null() || user_data.is_null() {
            return AUTOPLUG_SELECT_SKIP;
        }
        // SAFETY: `user_data` points to a live `RestrictCtx` owned by the signal closure.
        let ctx = unsafe { &*user_data.cast::<RestrictCtx>() };
        let (
            Some(object_get_name),
            Some(structure_get_name),
            Some(factory_get_metadata),
            Some(factory_get_uri_type),
        ) = (
            ctx.api.gst_object_get_name,
            ctx.api.gst_structure_get_name,
            ctx.api.gst_element_factory_get_metadata,
            ctx.api.gst_element_factory_get_uri_type,
        )
        else {
            return AUTOPLUG_SELECT_SKIP;
        };

        // SAFETY: `factory` is a non-null borrowed `GstElementFactory*` valid for this emission.
        let uri_type = unsafe { factory_get_uri_type(factory) };

        // SAFETY: `factory` is a live `GstObject*`; `gst_object_get_name` returns a GLib-allocated
        // string owned by `_name_guard` and freed on scope exit.
        let name_ptr = unsafe { object_get_name(factory) };
        if name_ptr.is_null() {
            return AUTOPLUG_SELECT_SKIP;
        }
        let _name_guard = GStrGuard { g_free: ctx.api.g_free, ptr: name_ptr.cast::<c_void>() };
        // SAFETY: `name_ptr` is non-null and NUL-terminated for `_name_guard`'s lifetime.
        let name = unsafe { CStr::from_ptr(name_ptr) }.to_str().ok();

        // SAFETY: `factory` is a live `GstElementFactory*`; `gst_element_factory_get_metadata`
        // returns NULL or a borrowed NUL-terminated string owned by `factory`.
        let klass_ptr = unsafe { factory_get_metadata(factory, c"klass".as_ptr()) };
        let klass = if klass_ptr.is_null() {
            None
        } else {
            // SAFETY: `klass_ptr` is non-null and NUL-terminated for `factory`'s lifetime.
            unsafe { CStr::from_ptr(klass_ptr) }.to_str().ok()
        };

        // SAFETY: `caps` is a non-null borrowed `GstCaps*` valid for this signal emission.
        let n = unsafe { (ctx.api.gst_caps_get_size)(caps) };
        appsrc_autoplug_select_decision(
            name,
            klass,
            uri_type,
            (0..n).map(|i| {
                // SAFETY: `i < n`; `gst_caps_get_structure` returns a borrowed `GstStructure*`.
                let st = unsafe { (ctx.api.gst_caps_get_structure)(caps, i) };
                if st.is_null() {
                    return None;
                }
                // SAFETY: `st` is non-null; `gst_structure_get_name` returns a borrowed
                // NUL-terminated string valid for `caps`'s lifetime.
                let media_ptr = unsafe { structure_get_name(st) };
                if media_ptr.is_null() {
                    return None;
                }
                // SAFETY: `media_ptr` is non-null and NUL-terminated.
                unsafe { CStr::from_ptr(media_ptr) }.to_str().ok()
            }),
        )
    }))
    .unwrap_or(AUTOPLUG_SELECT_SKIP)
}
