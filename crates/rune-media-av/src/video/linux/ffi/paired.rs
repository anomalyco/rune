//! `pad-added` / `no-more-pads` dynamic linking helpers for paired `uridecodebin` pipelines.

use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::video::linux::abi::GstApi;

use super::element::drop_boxed;

struct PadLinkCtx {
    api: GstApi,
    /// Owned strong reference to the downstream `GstElement` (released in `Drop`).
    sink_elem: *mut c_void,
    media_prefix: &'static str,
    linked: AtomicBool,
    missing: Arc<AtomicBool>,
}

// SAFETY: `sink_elem` is a refcounted, internally thread-safe `GstElement*`.
unsafe impl Send for PadLinkCtx {}
// SAFETY: `sink_elem` is a refcounted, internally thread-safe `GstElement*`.
unsafe impl Sync for PadLinkCtx {}

impl Drop for PadLinkCtx {
    fn drop(&mut self) {
        if !self.sink_elem.is_null() {
            // SAFETY: `self.sink_elem` holds one owned strong reference from `gst_object_ref`.
            unsafe { (self.api.gst_object_unref)(self.sink_elem) };
            self.sink_elem = ptr::null_mut();
        }
    }
}

/// Connects `pad-added` (linking the first pad whose caps structure name starts with
/// `media_prefix` to `sink_elem`'s static `"sink"` pad) and `no-more-pads` (setting `missing` if
/// no matching pad was linked).
pub(super) fn connect_pad_added_link(
    api: GstApi,
    src: *mut c_void,
    sink_elem: *mut c_void,
    media_prefix: &'static str,
    missing: Arc<AtomicBool>,
) -> bool {
    let Some(obj_ref) = api.gst_object_ref else {
        return false;
    };
    if src.is_null()
        || sink_elem.is_null()
        || api.gst_element_get_static_pad.is_none()
        || api.gst_pad_link.is_none()
        || api.gst_pad_is_linked.is_none()
        || api.gst_pad_get_current_caps.is_none()
        || api.gst_structure_get_name.is_none()
    {
        return false;
    }
    // SAFETY: `sink_elem` is a live `GstElement*`; `PadLinkCtx::drop` balances this ref.
    let reffed = unsafe { obj_ref(sink_elem) };
    if reffed.is_null() {
        return false;
    }
    let ctx = Arc::new(PadLinkCtx {
        api,
        sink_elem: reffed,
        media_prefix,
        linked: AtomicBool::new(false),
        missing,
    });
    let destroy: unsafe extern "C" fn(*mut c_void, *mut c_void) = drop_boxed::<Arc<PadLinkCtx>>;

    let add_ptr = Box::into_raw(Box::new(Arc::clone(&ctx)));
    let add_handler: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) = on_pad_added;
    // SAFETY: `src` is a live `uridecodebin` exposing `pad-added(GstElement*, GstPad*, gpointer)`.
    let add_id = unsafe {
        (api.g_signal_connect_data)(
            src,
            c"pad-added".as_ptr(),
            add_handler as *const c_void,
            add_ptr.cast::<c_void>(),
            destroy as *const c_void,
            0,
        )
    };
    if add_id == 0 {
        // SAFETY: connection failed; GLib will not invoke `drop_boxed`.
        drop(unsafe { Box::from_raw(add_ptr) });
        return false;
    }

    let done_ptr = Box::into_raw(Box::new(ctx));
    let done_handler: unsafe extern "C" fn(*mut c_void, *mut c_void) = on_no_more_pads;
    // SAFETY: `src` is a live `uridecodebin` exposing `no-more-pads(GstElement*, gpointer)`.
    let done_id = unsafe {
        (api.g_signal_connect_data)(
            src,
            c"no-more-pads".as_ptr(),
            done_handler as *const c_void,
            done_ptr.cast::<c_void>(),
            destroy as *const c_void,
            0,
        )
    };
    if done_id == 0 {
        // SAFETY: connection failed; GLib will not invoke `drop_boxed`.
        drop(unsafe { Box::from_raw(done_ptr) });
    }
    true
}

unsafe extern "C" fn on_pad_added(
    _src: *mut c_void,
    new_pad: *mut c_void,
    user_data: *mut c_void,
) {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if new_pad.is_null() || user_data.is_null() {
            return;
        }
        // SAFETY: `user_data` points to a live `Arc<PadLinkCtx>` owned by the signal closure.
        let ctx = unsafe { &*user_data.cast::<Arc<PadLinkCtx>>() };
        if ctx.linked.load(Ordering::Acquire) {
            return;
        }
        let (
            Some(get_static_pad),
            Some(pad_link),
            Some(pad_is_linked),
            Some(get_current_caps),
            Some(get_struct_name),
        ) = (
            ctx.api.gst_element_get_static_pad,
            ctx.api.gst_pad_link,
            ctx.api.gst_pad_is_linked,
            ctx.api.gst_pad_get_current_caps,
            ctx.api.gst_structure_get_name,
        )
        else {
            return;
        };
        // SAFETY: `new_pad` is a live `GstPad*`; returned `GstCaps*` (if non-null) is transfer-full
        // and unreffed via `gst_mini_object_unref` before returning.
        let matches = unsafe {
            let mut caps = get_current_caps(new_pad);
            if caps.is_null()
                && let Some(query_caps) = ctx.api.gst_pad_query_caps
            {
                caps = query_caps(new_pad, ptr::null_mut());
            }
            if caps.is_null() {
                return;
            }
            let ok = if (ctx.api.gst_caps_get_size)(caps.cast_const()) > 0 {
                let st = (ctx.api.gst_caps_get_structure)(caps.cast_const(), 0);
                if st.is_null() {
                    false
                } else {
                    let name_ptr = get_struct_name(st);
                    !name_ptr.is_null()
                        && CStr::from_ptr(name_ptr)
                            .to_str()
                            .is_ok_and(|name| name.starts_with(ctx.media_prefix))
                }
            } else {
                false
            };
            (ctx.api.gst_mini_object_unref)(caps);
            ok
        };
        if !matches {
            return;
        }
        // SAFETY: `ctx.sink_elem` is a live `GstElement*`; `"sink"` is transfer-full and unreffed.
        unsafe {
            let sink_pad = get_static_pad(ctx.sink_elem, c"sink".as_ptr());
            if sink_pad.is_null() {
                return;
            }
            if pad_is_linked(sink_pad) == 0 && pad_link(new_pad, sink_pad) == 0 {
                ctx.linked.store(true, Ordering::Release);
            }
            (ctx.api.gst_object_unref)(sink_pad);
        }
    }))
    .ok();
}

unsafe extern "C" fn on_no_more_pads(_src: *mut c_void, user_data: *mut c_void) {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if user_data.is_null() {
            return;
        }
        // SAFETY: `user_data` points to a live `Arc<PadLinkCtx>` owned by the signal closure.
        let ctx = unsafe { &*user_data.cast::<Arc<PadLinkCtx>>() };
        if !ctx.linked.load(Ordering::Acquire) {
            ctx.missing.store(true, Ordering::Release);
        }
    }))
    .ok();
}
