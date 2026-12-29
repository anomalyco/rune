//! Runtime-loaded Android NDK `AImageReader` (API 26+) bridge for zero-CPU-copy `MediaCodec` ->
//! `AHardwareBuffer` -> `NativeSurface` video delivery.
//!
//! Symbols are resolved lazily via `dlopen`/`dlsym` from `libmediandk.so` and `libandroid.so` so
//! the shared library carries zero new `DT_NEEDED` entries or hard undefined symbols and continues
//! to load cleanly on opt-in API 22–25 devices. Each acquired `AImage` keeps its owning
//! `AImageReader` alive through an `Arc`, and `HardwareBuffer::on_release` calls `AImage_delete`
//! directly in Rust after GPU completion and `AHardwareBuffer_release` with zero per-frame JNI
//! `GlobalRef`s.

#![allow(unsafe_code)]

use std::collections::HashMap;
use std::ffi::{CStr, c_int, c_void};
use std::os::fd::{FromRawFd, OwnedFd};
use std::ptr::{self, NonNull};
use std::sync::{Arc, Mutex, OnceLock};

use rune_core::android_ffi::{JNIEnv, jclass, jint, jlong, jobject};
use rune_media_av::video::android_bridge::{
    AHB_READER_MAX_IMAGES, AIMAGE_FORMAT_PRIVATE, AndroidHardwareFrame,
    color_info_from_media_format, format_crop_from_jni, log_video, resolve_ahb_crop,
    validate_frame_dimensions,
};
use rune_media_surface::native_surface::android::{
    AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE, HardwareBuffer,
};

use super::super::bridge::{LocalRef, jni_clear_exception, jni_guard};

const AMEDIA_OK: i32 = 0;
const AMEDIA_IMGREADER_NO_BUFFER_AVAILABLE: i32 = -30001;
const AMEDIA_IMGREADER_MAX_IMAGES_ACQUIRED: i32 = -30002;

const ACQUIRE_NONE: jint = 0;
const ACQUIRE_OK: jint = 1;
const ACQUIRE_ERR: jint = -1;

/// Android NDK `AImageCropRect` (`<media/NdkImage.h>`, exclusive `right` and `bottom`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct AImageCropRect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

type ReaderNewWithUsageFn =
    unsafe extern "C" fn(i32, i32, i32, u64, i32, *mut *mut c_void) -> i32;
type ReaderDeleteFn = unsafe extern "C" fn(*mut c_void);
type ReaderGetWindowFn = unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> i32;
type ReaderAcquireLatestAsyncFn =
    unsafe extern "C" fn(*mut c_void, *mut *mut c_void, *mut c_int) -> i32;
type ImageDeleteFn = unsafe extern "C" fn(*mut c_void);
type ImageGetHardwareBufferFn = unsafe extern "C" fn(*const c_void, *mut *mut c_void) -> i32;
type ImageGetCropRectFn = unsafe extern "C" fn(*const c_void, *mut AImageCropRect) -> i32;
type WindowToSurfaceFn = unsafe extern "C" fn(*mut JNIEnv, *mut c_void) -> jobject;

#[derive(Clone, Copy)]
struct NdkImageReaderFns {
    reader_new_with_usage: ReaderNewWithUsageFn,
    reader_delete: ReaderDeleteFn,
    reader_get_window: ReaderGetWindowFn,
    reader_acquire_latest_async: ReaderAcquireLatestAsyncFn,
    image_delete: ImageDeleteFn,
    image_get_hardware_buffer: ImageGetHardwareBufferFn,
    image_get_crop_rect: ImageGetCropRectFn,
    window_to_surface: WindowToSurfaceFn,
}

static NDK_FNS: OnceLock<Option<NdkImageReaderFns>> = OnceLock::new();

unsafe fn resolve_symbol(handle: *mut c_void, name: &CStr) -> *mut c_void {
    // SAFETY: `handle` is `RTLD_DEFAULT` or a live `dlopen` handle kept resident for the process
    // lifetime, and `name` is a NUL-terminated C string.
    unsafe { libc::dlsym(handle, name.as_ptr()) }
}

fn load_ndk_fns() -> Option<NdkImageReaderFns> {
    *NDK_FNS.get_or_init(|| {
        // SAFETY: static NUL-terminated library name; kept resident for the process lifetime so
        // cached function pointers remain valid.
        let media = unsafe {
            libc::dlopen(c"libmediandk.so".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL)
        };
        if media.is_null() {
            return None;
        }
        // SAFETY: `media` is a live `dlopen` handle for `libmediandk.so`.
        let (new_fn, del_fn, win_fn, acq_fn, img_del_fn, img_ahb_fn, img_crop_fn) = unsafe {
            (
                resolve_symbol(media, c"AImageReader_newWithUsage"),
                resolve_symbol(media, c"AImageReader_delete"),
                resolve_symbol(media, c"AImageReader_getWindow"),
                resolve_symbol(media, c"AImageReader_acquireLatestImageAsync"),
                resolve_symbol(media, c"AImage_delete"),
                resolve_symbol(media, c"AImage_getHardwareBuffer"),
                resolve_symbol(media, c"AImage_getCropRect"),
            )
        };
        if new_fn.is_null()
            || del_fn.is_null()
            || win_fn.is_null()
            || acq_fn.is_null()
            || img_del_fn.is_null()
            || img_ahb_fn.is_null()
            || img_crop_fn.is_null()
        {
            return None;
        }

        // SAFETY: `libandroid.so` is normally already loaded; fall back to `dlopen` if needed.
        let mut to_surface = unsafe { resolve_symbol(libc::RTLD_DEFAULT, c"ANativeWindow_toSurface") };
        if to_surface.is_null() {
            // SAFETY: static NUL-terminated library name; kept resident for the process lifetime.
            let android = unsafe {
                libc::dlopen(c"libandroid.so".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL)
            };
            if android.is_null() {
                return None;
            }
            // SAFETY: `android` is a live `dlopen` handle.
            to_surface = unsafe { resolve_symbol(android, c"ANativeWindow_toSurface") };
        }
        if to_surface.is_null() {
            return None;
        }

        // SAFETY: each resolved symbol matches its documented Android NDK API 24/26+ C signature.
        Some(unsafe {
            NdkImageReaderFns {
                reader_new_with_usage: std::mem::transmute::<*mut c_void, ReaderNewWithUsageFn>(new_fn),
                reader_delete: std::mem::transmute::<*mut c_void, ReaderDeleteFn>(del_fn),
                reader_get_window: std::mem::transmute::<*mut c_void, ReaderGetWindowFn>(win_fn),
                reader_acquire_latest_async: std::mem::transmute::<
                    *mut c_void,
                    ReaderAcquireLatestAsyncFn,
                >(acq_fn),
                image_delete: std::mem::transmute::<*mut c_void, ImageDeleteFn>(img_del_fn),
                image_get_hardware_buffer: std::mem::transmute::<
                    *mut c_void,
                    ImageGetHardwareBufferFn,
                >(img_ahb_fn),
                image_get_crop_rect: std::mem::transmute::<*mut c_void, ImageGetCropRectFn>(
                    img_crop_fn,
                ),
                window_to_surface: std::mem::transmute::<*mut c_void, WindowToSurfaceFn>(to_surface),
            }
        })
    })
}

/// Refcounted owner of an NDK `AImageReader*`. Kept alive by every outstanding [`OwnedAImage`] so
/// `AImageReader_delete` always runs strictly after all acquired `AImage`s are deleted.
struct AhbReaderInner {
    ptr: NonNull<c_void>,
    fns: NdkImageReaderFns,
}

// SAFETY: `AImageReader` internally synchronizes buffer acquisition and `AImage_delete` across
// threads via its internal mutex, and `AImageReader_delete` runs once when the last `Arc` drops.
unsafe impl Send for AhbReaderInner {}
// SAFETY: Shared access only invokes thread-safe `AImageReader_*` / `AImage_delete` NDK calls.
unsafe impl Sync for AhbReaderInner {}

impl Drop for AhbReaderInner {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` is an owned `AImageReader*` created by `AImageReader_newWithUsage`,
        // and every `OwnedAImage` referencing it has already called `AImage_delete`.
        unsafe { (self.fns.reader_delete)(self.ptr.as_ptr()) };
    }
}

/// Owned `AImage*` holding a strong reference to its parent [`AhbReaderInner`].
///
/// Rust executes `Drop::drop` (`AImage_delete`) before dropping `self.reader`, guaranteeing the
/// reader outlives the image even when the player closes while a frame is paused or in flight.
struct OwnedAImage {
    ptr: NonNull<c_void>,
    reader: Arc<AhbReaderInner>,
}

// SAFETY: `OwnedAImage` holds exclusive ownership of `ptr` and is only deleted once on `Drop`
// (including from GPU completion threads via `HardwareBuffer::on_release`).
unsafe impl Send for OwnedAImage {}

impl Drop for OwnedAImage {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` was acquired from `self.reader` and has not been deleted yet.
        unsafe { (self.reader.fns.image_delete)(self.ptr.as_ptr()) };
    }
}

#[derive(Default)]
struct AhbSlot {
    reader: Option<Arc<AhbReaderInner>>,
    pending: Option<Result<AndroidHardwareFrame, String>>,
    closed: bool,
}

static AHB_REGISTRY: OnceLock<Mutex<HashMap<u64, Arc<Mutex<AhbSlot>>>>> = OnceLock::new();

fn registry() -> &'static Mutex<HashMap<u64, Arc<Mutex<AhbSlot>>>> {
    AHB_REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lookup_slot(wake_id: u64) -> Option<Arc<Mutex<AhbSlot>>> {
    if wake_id == 0 {
        return None;
    }
    registry().lock().unwrap_or_else(|e| e.into_inner()).get(&wake_id).cloned()
}

/// Registers an AHB slot keyed by the session's monotonic `wake_id` before calling
/// `RuneMediaPlayer.open` / `openPaired`.
pub(super) fn register_slot(wake_id: u64) {
    if wake_id == 0 {
        return;
    }
    let slot = Arc::new(Mutex::new(AhbSlot::default()));
    registry().lock().unwrap_or_else(|e| e.into_inner()).insert(wake_id, slot);
}

/// Marks the session's AHB slot closed and removes it from the registry, dropping any unconsumed
/// frame and the slot's reader reference outside the mutex. In-flight GPU frames keep the
/// underlying `AImageReader` alive via their own `Arc` until `on_release` runs.
pub(super) fn unregister_slot(wake_id: u64) {
    if wake_id == 0 {
        return;
    }
    let slot = registry().lock().unwrap_or_else(|e| e.into_inner()).remove(&wake_id);
    let Some(slot) = slot else { return };
    let (pending, reader) = {
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        guard.closed = true;
        (guard.pending.take(), guard.reader.take())
    };
    drop(pending);
    drop(reader);
}

/// Pops the latest acquired `AHardwareBuffer` frame (or hard acquisition error) for `wake_id`.
pub(super) fn take_frame(wake_id: u64) -> Option<Result<AndroidHardwareFrame, String>> {
    let slot = lookup_slot(wake_id)?;
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    guard.pending.take()
}

fn adopt_fence(fd: c_int) -> Option<OwnedFd> {
    (fd >= 0).then(|| {
        // SAFETY: `AImageReader_acquireLatestImageAsync` transfers ownership of a valid
        // `sync_file` descriptor whenever `acquireFenceFd >= 0`.
        unsafe { OwnedFd::from_raw_fd(fd) }
    })
}

fn drain_reader(reader: &Arc<AhbReaderInner>) {
    let mut img_ptr: *mut c_void = ptr::null_mut();
    let mut fence_fd: c_int = -1;
    // SAFETY: `reader.ptr` is a live `AImageReader*`; out-pointers are valid writable stack slots.
    let status = unsafe {
        (reader.fns.reader_acquire_latest_async)(reader.ptr.as_ptr(), &mut img_ptr, &mut fence_fd)
    };
    drop(adopt_fence(fence_fd));
    if status == AMEDIA_OK
        && let Some(ptr) = NonNull::new(img_ptr)
    {
        drop(OwnedAImage { ptr, reader: Arc::clone(reader) });
    }
}

/// Creates an `AImageReader` (`AIMAGE_FORMAT_PRIVATE` + `USAGE_GPU_SAMPLED_IMAGE`) for `wake_id`
/// and returns its `android.view.Surface` as a JNI local reference, or null to fall back to CPU
/// `ImageReader(YUV_420_888)`.
pub(super) unsafe extern "system" fn native_ahb_create_surface(
    env: *mut JNIEnv,
    _cls: jclass,
    wake_handle: jlong,
    width: jint,
    height: jint,
) -> jobject {
    jni_guard(ptr::null_mut(), || {
        let Ok(wake_id) = u64::try_from(wake_handle) else { return ptr::null_mut() };
        let Some(slot) = lookup_slot(wake_id) else { return ptr::null_mut() };
        if slot.lock().unwrap_or_else(|e| e.into_inner()).closed {
            return ptr::null_mut();
        }
        let (Ok(w), Ok(h)) = (u32::try_from(width), u32::try_from(height)) else {
            return ptr::null_mut();
        };
        if validate_frame_dimensions(w, h).is_err() {
            return ptr::null_mut();
        }
        let Some(fns) = load_ndk_fns() else {
            log_video(format_args!("AImageReader NDK symbols unavailable; using CPU YUV_420_888"));
            return ptr::null_mut();
        };

        let mut reader_ptr: *mut c_void = ptr::null_mut();
        // SAFETY: dimensions are validated positive `i32`s and `reader_ptr` is a valid out-pointer.
        let status = unsafe {
            (fns.reader_new_with_usage)(
                width,
                height,
                AIMAGE_FORMAT_PRIVATE,
                AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE,
                AHB_READER_MAX_IMAGES,
                &mut reader_ptr,
            )
        };
        let Some(reader_nn) = NonNull::new(reader_ptr).filter(|_| status == AMEDIA_OK) else {
            log_video(format_args!(
                "AImageReader_newWithUsage({width}x{height}) failed (status {status}); using CPU YUV_420_888"
            ));
            return ptr::null_mut();
        };
        let reader = Arc::new(AhbReaderInner { ptr: reader_nn, fns });

        let mut window_ptr: *mut c_void = ptr::null_mut();
        // SAFETY: `reader.ptr` is a live `AImageReader*`; the returned `ANativeWindow*` is owned by
        // `reader` and does not need `ANativeWindow_release`.
        let win_status = unsafe { (fns.reader_get_window)(reader.ptr.as_ptr(), &mut window_ptr) };
        if win_status != AMEDIA_OK || window_ptr.is_null() {
            log_video(format_args!(
                "AImageReader_getWindow failed (status {win_status}); using CPU YUV_420_888"
            ));
            return ptr::null_mut();
        }

        // SAFETY: `env` is a valid attached `JNIEnv*` and `window_ptr` is a live `ANativeWindow*`.
        // Returns a new JNI local ref to `android.view.Surface` (or null on failure).
        let surface = unsafe { (fns.window_to_surface)(env, window_ptr) };
        // SAFETY: `env` is a valid attached `JNIEnv*`.
        if unsafe { jni_clear_exception(env) } || surface.is_null() {
            log_video(format_args!("ANativeWindow_toSurface failed; using CPU YUV_420_888"));
            return ptr::null_mut();
        }

        let (accepted, old_pending, old_reader) = {
            let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
            if guard.closed {
                (false, None, None)
            } else {
                let prev_pending = guard.pending.take();
                let prev_reader = guard.reader.replace(Arc::clone(&reader));
                (true, prev_pending, prev_reader)
            }
        };
        drop(old_pending);
        drop(old_reader);
        if !accepted {
            // SAFETY: `env` is attached and `surface` is a freshly returned local ref.
            drop(unsafe { LocalRef::adopt(env, surface) });
            return ptr::null_mut();
        }
        surface
    })
}

/// Acquires the latest decoded `AImage` and its `sync_file` acquire fence, wraps its
/// `AHardwareBuffer` with metadata and an `on_release` hook, and stores it in `wake_id`'s slot.
///
/// Returns `1` when a frame was queued, `0` when no buffer is currently available (or all pool
/// slots are busy), and `-1` on a hard AHB error (queued so `pull()` downgrades to CPU).
#[allow(clippy::too_many_arguments)]
pub(super) unsafe extern "system" fn native_ahb_acquire_frame(
    _env: *mut JNIEnv,
    _cls: jclass,
    wake_handle: jlong,
    pts_us: jlong,
    rotation_degrees: jint,
    color_standard: jint,
    color_range: jint,
    color_transfer: jint,
    hdr_peak_nits: jint,
    crop_left: jint,
    crop_top: jint,
    crop_right: jint,
    crop_bottom: jint,
) -> jint {
    jni_guard(ACQUIRE_NONE, || {
        let Ok(wake_id) = u64::try_from(wake_handle) else { return ACQUIRE_NONE };
        let Some(slot) = lookup_slot(wake_id) else { return ACQUIRE_NONE };
        let reader = {
            let guard = slot.lock().unwrap_or_else(|e| e.into_inner());
            if guard.closed {
                return ACQUIRE_NONE;
            }
            guard.reader.clone()
        };
        let Some(reader) = reader else { return ACQUIRE_NONE };

        let mut img_ptr: *mut c_void = ptr::null_mut();
        let mut fence_fd: c_int = -1;
        // SAFETY: `reader.ptr` is a live `AImageReader*`; out-pointers are valid stack storage.
        let status = unsafe {
            (reader.fns.reader_acquire_latest_async)(
                reader.ptr.as_ptr(),
                &mut img_ptr,
                &mut fence_fd,
            )
        };
        let fence = adopt_fence(fence_fd);
        if status == AMEDIA_IMGREADER_NO_BUFFER_AVAILABLE
            || status == AMEDIA_IMGREADER_MAX_IMAGES_ACQUIRED
        {
            return ACQUIRE_NONE;
        }
        let outcome = if status != AMEDIA_OK {
            Err(format!("AImageReader_acquireLatestImageAsync failed (status {status})"))
        } else if let Some(ptr) = NonNull::new(img_ptr) {
            let image = OwnedAImage { ptr, reader: Arc::clone(&reader) };
            let format_crop = format_crop_from_jni(crop_left, crop_top, crop_right, crop_bottom);
            build_hardware_frame(
                image,
                fence,
                pts_us,
                rotation_degrees,
                color_standard,
                color_range,
                color_transfer,
                hdr_peak_nits,
                format_crop,
            )
        } else {
            return ACQUIRE_NONE;
        };

        let code = if outcome.is_ok() { ACQUIRE_OK } else { ACQUIRE_ERR };
        let (stored, displaced) = {
            let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
            if guard.closed {
                (false, Some(outcome))
            } else {
                (true, guard.pending.replace(outcome))
            }
        };
        // Drop any superseded frame outside the slot lock so `AImage_delete` runs immediately.
        drop(displaced);
        if stored { code } else { ACQUIRE_NONE }
    })
}

#[allow(clippy::too_many_arguments)]
fn build_hardware_frame(
    image: OwnedAImage,
    fence: Option<OwnedFd>,
    pts_us: i64,
    rotation_degrees: i32,
    color_standard: i32,
    color_range: i32,
    color_transfer: i32,
    hdr_peak_nits: i32,
    format_crop: Option<[i32; 4]>,
) -> Result<AndroidHardwareFrame, String> {
    let fns = image.reader.fns;
    let mut ahb_ptr: *mut c_void = ptr::null_mut();
    // SAFETY: `image.ptr` is a live `AImage*` and `ahb_ptr` is a valid writable out-pointer.
    let status = unsafe { (fns.image_get_hardware_buffer)(image.ptr.as_ptr(), &mut ahb_ptr) };
    if status != AMEDIA_OK || ahb_ptr.is_null() {
        return Err(format!("AImage_getHardwareBuffer failed (status {status})"));
    }

    let mut crop_raw = AImageCropRect::default();
    // SAFETY: `image.ptr` is a live `AImage*` and `crop_raw` is a valid writable `AImageCropRect`.
    let crop_status = unsafe { (fns.image_get_crop_rect)(image.ptr.as_ptr(), &mut crop_raw) };
    let image_crop = (crop_status == AMEDIA_OK)
        .then_some([crop_raw.left, crop_raw.top, crop_raw.right, crop_raw.bottom]);

    // SAFETY: `ahb_ptr` is a live `AHardwareBuffer*` owned by `image`; `from_raw` retains a +1
    // reference via `AHardwareBuffer_acquire` and validates `AHardwareBuffer_Desc` (rejecting
    // protected content and unsupported formats/usage). `image` is moved into `on_release`, which
    // fires strictly after GPU completion and `AHardwareBuffer_release`.
    let mut buffer = unsafe { HardwareBuffer::from_raw(ahb_ptr) }?;
    let coded_size = buffer.size();
    let (full_range, color) =
        color_info_from_media_format(color_standard, color_range, color_transfer);
    buffer = buffer.with_color(color).with_full_range(full_range);
    if let Some(fd) = fence {
        buffer = buffer.acquire_fence(fd);
    }
    if hdr_peak_nits > 0 {
        buffer = buffer.with_hdr_peak_nits(hdr_peak_nits as f32);
    }
    buffer = buffer.on_release(move || drop(image));
    let crop = resolve_ahb_crop(coded_size, image_crop, format_crop);
    Ok(AndroidHardwareFrame { buffer, crop, rotation_degrees, pts_us })
}

/// Discards any queued pending frame and drains the latest buffered `AImage` (called on seek flush
/// or when a freshly acquired frame is superseded by a pending seek).
pub(super) unsafe extern "system" fn native_ahb_flush(
    _env: *mut JNIEnv,
    _cls: jclass,
    wake_handle: jlong,
) {
    jni_guard((), || {
        let Ok(wake_id) = u64::try_from(wake_handle) else { return };
        let Some(slot) = lookup_slot(wake_id) else { return };
        let (pending, reader) = {
            let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
            (guard.pending.take(), guard.reader.clone())
        };
        drop(pending);
        if let Some(reader) = reader {
            drain_reader(&reader);
        }
    });
}

/// Drops the slot's `AImageReader` reference immediately (for example when `MediaCodec.configure`
/// rejects the AHB surface and Kotlin falls back to CPU `ImageReader`).
pub(super) unsafe extern "system" fn native_ahb_release(
    _env: *mut JNIEnv,
    _cls: jclass,
    wake_handle: jlong,
) {
    jni_guard((), || {
        let Ok(wake_id) = u64::try_from(wake_handle) else { return };
        let Some(slot) = lookup_slot(wake_id) else { return };
        let (pending, reader) = {
            let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
            (guard.pending.take(), guard.reader.take())
        };
        drop(pending);
        drop(reader);
    });
}
