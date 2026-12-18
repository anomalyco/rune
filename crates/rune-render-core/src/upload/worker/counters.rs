//! Per-thread upload counters and half-write test hooks for [`super::ImageUploadWorker`].

#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
use std::sync::{Arc, Mutex};

/// Per-thread counters for image GPU work, used by tests to assert zero UI-thread image texture
/// creation, writes, or clears when images upload off-thread (#6107).
#[cfg(any(test, feature = "test-hooks"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImageUploadThreadCounters {
    pub textures_created: u64,
    pub texture_writes: u64,
    pub textures_adopted: u64,
    pub gpu_copies: u64,
    pub upload_pages_visited: u64,
    pub upload_encoders_submitted: u64,
    pub ring_rotations: u64,
    pub ring_catchup_bytes: u64,
}

#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    static THREAD_COUNTERS: std::cell::Cell<ImageUploadThreadCounters> =
        const { std::cell::Cell::new(ImageUploadThreadCounters {
            textures_created: 0,
            texture_writes: 0,
            textures_adopted: 0,
            gpu_copies: 0,
            upload_pages_visited: 0,
            upload_encoders_submitted: 0,
            ring_rotations: 0,
            ring_catchup_bytes: 0,
        }) };
}

/// Returns and resets the calling thread's image GPU work counters.
#[cfg(any(test, feature = "test-hooks"))]
pub fn take_image_upload_thread_counters() -> ImageUploadThreadCounters {
    THREAD_COUNTERS.with(|c| c.replace(ImageUploadThreadCounters::default()))
}

#[cfg(any(test, feature = "test-hooks"))]
#[inline]
pub(crate) fn note_texture_created() {
    THREAD_COUNTERS.with(|c| {
        let mut v = c.get();
        v.textures_created = v.textures_created.saturating_add(1);
        c.set(v);
    });
}

#[cfg(any(test, feature = "test-hooks"))]
#[inline]
pub(crate) fn note_texture_write() {
    THREAD_COUNTERS.with(|c| {
        let mut v = c.get();
        v.texture_writes = v.texture_writes.saturating_add(1);
        c.set(v);
    });
}

#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[inline]
pub(crate) fn note_texture_adopted() {
    THREAD_COUNTERS.with(|c| {
        let mut v = c.get();
        v.textures_adopted = v.textures_adopted.saturating_add(1);
        c.set(v);
    });
}

#[cfg(any(test, feature = "test-hooks"))]
#[inline]
pub(crate) fn note_gpu_copy() {
    THREAD_COUNTERS.with(|c| {
        let mut v = c.get();
        v.gpu_copies = v.gpu_copies.saturating_add(1);
        c.set(v);
    });
}

#[cfg(any(test, feature = "test-hooks"))]
#[inline]
pub(crate) fn note_upload_page_visited() {
    THREAD_COUNTERS.with(|c| {
        let mut v = c.get();
        v.upload_pages_visited = v.upload_pages_visited.saturating_add(1);
        c.set(v);
    });
}

#[cfg(any(test, feature = "test-hooks"))]
#[inline]
pub(crate) fn note_ring_rotation() {
    THREAD_COUNTERS.with(|c| {
        let mut v = c.get();
        v.ring_rotations = v.ring_rotations.saturating_add(1);
        c.set(v);
    });
}

#[cfg(any(test, feature = "test-hooks"))]
#[inline]
pub(crate) fn note_ring_catchup_bytes(bytes: u64) {
    THREAD_COUNTERS.with(|c| {
        let mut v = c.get();
        v.ring_catchup_bytes = v.ring_catchup_bytes.saturating_add(bytes);
        c.set(v);
    });
}

#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
static UPLOAD_ENCODERS_SUBMITTED: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[inline]
pub(crate) fn note_upload_encoder_submitted() {
    UPLOAD_ENCODERS_SUBMITTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    THREAD_COUNTERS.with(|c| {
        let mut v = c.get();
        v.upload_encoders_submitted = v.upload_encoders_submitted.saturating_add(1);
        c.set(v);
    });
}

/// Process-wide count of batched off-thread upload encoders submitted by `ImageUploadWorker`.
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
pub fn upload_encoders_submitted() -> u64 {
    UPLOAD_ENCODERS_SUBMITTED.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
type HalfWriteHook = Arc<dyn Fn() + Send + Sync>;

#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
static HALF_WRITE_HOOKS: Mutex<Vec<((u64, rune_image::ImageId), HalfWriteHook)>> =
    Mutex::new(Vec::new());

/// Test hook: pauses the upload worker for `(device_key, image_id)` immediately after writing the
/// top half of mip 0 so tests can verify no frame ever samples a half-written texture (#6107).
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
pub fn install_half_write_hook(
    device_key: u64,
    image_id: rune_image::ImageId,
    hook: Arc<dyn Fn() + Send + Sync>,
) {
    let mut list = HALF_WRITE_HOOKS.lock().unwrap_or_else(|e| e.into_inner());
    list.retain(|&(k, _)| k != (device_key, image_id));
    list.push(((device_key, image_id), hook));
}

/// Removes a previously installed half-write pause hook for `(device_key, image_id)`.
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
pub fn clear_half_write_hook(device_key: u64, image_id: rune_image::ImageId) {
    let mut list = HALF_WRITE_HOOKS.lock().unwrap_or_else(|e| e.into_inner());
    list.retain(|&(k, _)| k != (device_key, image_id));
}

#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
pub(super) fn lookup_half_write_hook(
    device_key: u64,
    image_id: rune_image::ImageId,
) -> Option<HalfWriteHook> {
    let list = HALF_WRITE_HOOKS.lock().unwrap_or_else(|e| e.into_inner());
    list.iter()
        .find(|&&(k, _)| k == (device_key, image_id))
        .map(|(_, h)| Arc::clone(h))
}

#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
static DISABLED_COMPRESSION: Mutex<Vec<(u64, rune_gpu::Features)>> = Mutex::new(Vec::new());

#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
pub(crate) fn set_disabled_compression_features(device_key: u64, features: rune_gpu::Features) {
    let mut list = DISABLED_COMPRESSION.lock().unwrap_or_else(|e| e.into_inner());
    list.retain(|&(k, _)| k != device_key);
    if !features.is_empty() {
        list.push((device_key, features));
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn worker_disabled_compression_features(device_key: u64) -> rune_gpu::Features {
    #[cfg(any(test, feature = "test-hooks"))]
    {
        let list = DISABLED_COMPRESSION.lock().unwrap_or_else(|e| e.into_inner());
        list.iter().find(|&&(k, _)| k == device_key).map_or(rune_gpu::Features::empty(), |&(_, f)| f)
    }
    #[cfg(not(any(test, feature = "test-hooks")))]
    {
        let _unused = device_key;
        rune_gpu::Features::empty()
    }
}
