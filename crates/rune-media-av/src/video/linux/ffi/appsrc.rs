//! GStreamer `appsrc://` `source-setup`, `need-data`, and `seek-data` callbacks for finite and
//! live [`MediaStreamSlot`] byte streams.

use std::ffi::{c_int, c_uint, c_void};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::video::linux::abi::{
    GST_APP_STREAM_TYPE_RANDOM_ACCESS, GST_APP_STREAM_TYPE_STREAM, GstApi,
};
use crate::video::linux::lifecycle::{APPSRC_MAX_CHUNK, MediaStreamSlot, appsrc_read_len};

use super::element::drop_boxed;

struct StreamSetupCtx {
    api: GstApi,
    stream: MediaStreamSlot,
}

struct AppSrcFeedCtx {
    api: GstApi,
    stream: MediaStreamSlot,
    offset: AtomicU64,
}

/// Connects `playbin`'s `source-setup` signal to feed an in-memory [`MediaStreamSlot`] through
/// GStreamer's `appsrc` (`appsrc://`).
pub(super) fn connect_source_setup_stream(api: GstApi, playbin: *mut c_void, stream: MediaStreamSlot) {
    let ctx = Box::into_raw(Box::new(StreamSetupCtx { api, stream }));
    let handler: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) =
        on_source_setup_stream;
    let destroy: unsafe extern "C" fn(*mut c_void, *mut c_void) = drop_boxed::<StreamSetupCtx>;
    // SAFETY: `playbin` is a live `playbin` element; `destroy` frees `ctx` on finalize.
    let id = unsafe {
        (api.g_signal_connect_data)(
            playbin,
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
            // SAFETY: `source` is the `appsrc` element created by `playbin` for `appsrc://`.
            let _flow = unsafe { (ctx.api.gst_app_src_end_of_stream)(source) };
            return;
        };
        let is_live = stream.is_live();
        let (len, stream_type) = if is_live {
            (-1, GST_APP_STREAM_TYPE_STREAM)
        } else {
            (i64::try_from(stream.len()).unwrap_or(-1), GST_APP_STREAM_TYPE_RANDOM_ACCESS)
        };
        drop(stream);
        // SAFETY: `source` is the `appsrc` element created by `playbin` for `appsrc://`.
        unsafe {
            (ctx.api.gst_app_src_set_size)(source, len);
            (ctx.api.gst_app_src_set_stream_type)(source, stream_type);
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
        if is_live {
            return;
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
        let want = appsrc_read_len(length);
        let pos = ctx.offset.load(Ordering::Acquire);
        let (buf, read) = if stream.is_live() {
            let mut buf = vec![0u8; want];
            match stream.read_live(&mut buf, ctx.stream.cancel()) {
                Ok(n) if n > 0 => {
                    let n = n.min(buf.len());
                    (buf, n)
                }
                _ => {
                    // SAFETY: `appsrc` is a live `GstAppSrc*`.
                    let _flow = unsafe { (ctx.api.gst_app_src_end_of_stream)(appsrc) };
                    return;
                }
            }
        } else {
            let total = stream.len();
            if pos >= total {
                // SAFETY: `appsrc` is a live `GstAppSrc*`.
                let _flow = unsafe { (ctx.api.gst_app_src_end_of_stream)(appsrc) };
                return;
            }
            let remaining = usize::try_from(total - pos).unwrap_or(APPSRC_MAX_CHUNK);
            let mut buf = vec![0u8; want.min(remaining)];
            match stream.read_at(pos, &mut buf) {
                Ok(n) if n > 0 => {
                    let n = n.min(buf.len());
                    (buf, n)
                }
                _ => {
                    // SAFETY: `appsrc` is a live `GstAppSrc*`.
                    let _flow = unsafe { (ctx.api.gst_app_src_end_of_stream)(appsrc) };
                    return;
                }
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
        if !stream.is_live() && offset <= stream.len() {
            ctx.offset.store(offset, Ordering::Release);
            1
        } else {
            0
        }
    }))
    .unwrap_or(0)
}
