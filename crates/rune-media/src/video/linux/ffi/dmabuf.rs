//! Zero-copy GStreamer dmabuf plane extraction and render-GPU `GstRegistry` decoder rank
//! synchronization.

use crate::lock::lock;
use crate::native_surface::linux::{
    DRM_FORMAT_MOD_INVALID, Dmabuf, DmabufBuffer, DmabufPlane, RenderGpuInfo,
};
use crate::video::linux::abi::{GList, GstApi, GstVideoMeta};
use crate::video::linux::caps::{DrmFormatCaps, NegotiatedCaps};
use crate::video::linux::gpu::score_decoder_factory;
use std::ffi::{CStr, c_int, c_uint, c_void};
use std::os::fd::{FromRawFd, OwnedFd};
use std::ptr;
use std::sync::{Arc, Mutex};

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
/// Returns `None` (triggering seamless fallback to `gst_buffer_map` CPU unpacking) if any required
/// dmabuf symbol is absent, `drm` carries an invalid/unadvertised modifier, `GstVideoMeta` is
/// missing or out of range, any plane's `GstMemory` is not a dmabuf, `fcntl(F_DUPFD_CLOEXEC)`
/// fails, or [`DmabufBuffer::from_planes`] rejects the plane layout.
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

struct RankSyncState {
    applied_gpu: Option<RenderGpuInfo>,
    /// Original GStreamer ranks saved before first mutation so GPU switches or reverting to
    /// unknown/software GPUs restore exact factory defaults.
    original_ranks: Vec<(String, c_uint)>,
}

static RANK_SYNC: Mutex<RankSyncState> =
    Mutex::new(RankSyncState { applied_gpu: None, original_ranks: Vec::new() });

/// Synchronizes GStreamer hardware video decoder factory ranks in `GstRegistry` so `playbin3` /
/// `playbin` prefers decoders matching Rune's active Vulkan render GPU on hybrid machines.
///
/// Guarded by a process-wide mutex and idempotent when `gpu` has not changed; leaves all default
/// ranks untouched when `gpu` is `None` or an unknown/software GPU.
pub(in crate::video::linux) fn sync_decoder_ranks(api: GstApi, gpu: Option<&RenderGpuInfo>) {
    let mut state = lock(&RANK_SYNC);
    if state.applied_gpu.as_ref() == gpu {
        return;
    }

    let (
        Some(registry_get),
        Some(elem_factory_get_type),
        Some(get_feature_list),
        Some(object_get_name),
        Some(feature_get_rank),
        Some(feature_set_rank),
        Some(feature_list_free),
    ) = (
        api.gst_registry_get,
        api.gst_element_factory_get_type,
        api.gst_registry_get_feature_list,
        api.gst_object_get_name,
        api.gst_plugin_feature_get_rank,
        api.gst_plugin_feature_set_rank,
        api.gst_plugin_feature_list_free,
    )
    else {
        state.applied_gpu = gpu.cloned();
        return;
    };

    // SAFETY: `gst_registry_get` returns the process-global singleton `GstRegistry*` (transfer-none)
    // and `gst_element_factory_get_type` returns `GST_TYPE_ELEMENT_FACTORY`.
    let registry = unsafe { registry_get() };
    if registry.is_null() {
        return;
    }
    // SAFETY: `registry` is live; returned `GList*` is transfer-full and freed by `ListGuard`.
    let list = unsafe { get_feature_list(registry, elem_factory_get_type()) };

    struct ListGuard {
        free: unsafe extern "C" fn(*mut GList),
        head: *mut GList,
    }
    impl Drop for ListGuard {
        fn drop(&mut self) {
            if !self.head.is_null() {
                // SAFETY: `self.head` was returned by `gst_registry_get_feature_list`.
                unsafe { (self.free)(self.head) };
            }
        }
    }
    let _guard = ListGuard { free: feature_list_free, head: list };

    let mut node = list;
    while !node.is_null() {
        // SAFETY: `node` is a live `GList` cell owned by `_guard`.
        let (feature, next) = unsafe { ((*node).data, (*node).next) };
        node = next;
        if feature.is_null() {
            continue;
        }
        // SAFETY: `feature` is a live `GstElementFactory*` (`GstObject` subclass);
        // `gst_object_get_name` returns a GLib-allocated string freed via `g_free`.
        let name_ptr = unsafe { object_get_name(feature) };
        if name_ptr.is_null() {
            continue;
        }
        // SAFETY: `name_ptr` is non-null and NUL-terminated until `g_free` runs immediately below.
        let name_owned = unsafe { CStr::from_ptr(name_ptr) }.to_str().ok().map(str::to_owned);
        // SAFETY: `name_ptr` was allocated by `gst_object_get_name`.
        unsafe { (api.g_free)(name_ptr.cast::<c_void>()) };
        let Some(name) = name_owned else {
            continue;
        };

        if let Some(target_rank) = score_decoder_factory(&name, gpu) {
            if !state.original_ranks.iter().any(|(saved, _)| saved.as_str() == name.as_str()) {
                // SAFETY: `feature` is a live `GstPluginFeature*`.
                let orig = unsafe { feature_get_rank(feature) };
                state.original_ranks.push((name, orig));
            }
            let rank = c_uint::try_from(target_rank).unwrap_or(0);
            // SAFETY: `feature` is a live `GstPluginFeature*` and `RANK_SYNC` serializes rank writes.
            unsafe { feature_set_rank(feature, rank) };
        } else if let Some(&(_, orig)) =
            state.original_ranks.iter().find(|(saved, _)| saved.as_str() == name.as_str())
        {
            // SAFETY: restores the saved original `GstRank` under `RANK_SYNC`.
            unsafe { feature_set_rank(feature, orig) };
        }
    }

    state.applied_gpu = gpu.cloned();
}
