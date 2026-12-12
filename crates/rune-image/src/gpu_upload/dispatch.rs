//! Global off-UI-thread GPU uploader registry, budgeted decode-worker tail publication, and
//! head-upload dispatch for [`super`].

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, Weak};

use super::GpuUploadPayload;
use crate::{Decoded, DecodedSlot, GpuOnlyImage, State};

/// Pluggable off-UI-thread GPU texture upload worker registered by `rune-render`.
///
/// `rune-image` stores only `Weak<dyn GpuImageUploader>` references so dropping a GPU or window
/// never leaks a device handle.
pub trait GpuImageUploader: Send + Sync + 'static {
    /// Process-unique key identifying the target GPU device (`DeviceKey::as_u64()`).
    fn device_key(&self) -> u64;
    /// Maximum 2D texture dimension supported by the target device.
    fn max_texture_dim(&self) -> u32;
    /// Whether the target device is still live and accepting uploads.
    fn is_live(&self) -> bool;
    /// Enqueues an off-UI-thread texture creation and mip upload job.
    fn enqueue(&self, payload: GpuUploadPayload) -> bool;
    /// Synchronously allocates and writes the image's primary `<= 64 px` tail mip into this
    /// device's shared tail pool from a background decode worker thread (off the UI thread).
    /// Returns `true` when a tail was published into `payload`'s slot.
    fn publish_tail_sync(&self, _payload: &GpuUploadPayload) -> bool {
        false
    }
}

static UPLOADERS: Mutex<Vec<Weak<dyn GpuImageUploader>>> = Mutex::new(Vec::new());

/// Registers a weak device uploader handle, pruning any dead entries.
pub fn register_gpu_uploader(uploader: Weak<dyn GpuImageUploader>) {
    let key = uploader.upgrade().map(|u| u.device_key());
    let mut list = UPLOADERS.lock().unwrap_or_else(|e| e.into_inner());
    list.retain(|w| {
        w.upgrade()
            .is_some_and(|u| u.is_live() && Some(u.device_key()) != key)
    });
    if key.is_some() {
        list.push(uploader);
    }
}

/// Removes the uploader matching `device_key` (and any dead entries) from the registry.
pub fn unregister_gpu_uploader(device_key: u64) {
    let mut list = UPLOADERS.lock().unwrap_or_else(|e| e.into_inner());
    list.retain(|w| {
        w.upgrade()
            .is_some_and(|u| u.is_live() && u.device_key() != device_key)
    });
}

/// Returns live registered uploaders (optionally filtered to `only_device`).
pub(crate) fn live_uploaders(only_device: Option<u64>) -> Vec<Arc<dyn GpuImageUploader>> {
    let mut list = UPLOADERS.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::new();
    list.retain(|w| {
        if let Some(u) = w.upgrade() && u.is_live() {
            if only_device.is_none_or(|k| u.device_key() == k) {
                out.push(u);
            }
            true
        } else {
            false
        }
    });
    out
}

/// Returns `true` when `device_key` currently has a live registered off-thread GPU uploader.
pub(crate) fn has_live_uploader(device_key: u64) -> bool {
    let mut list = UPLOADERS.lock().unwrap_or_else(|e| e.into_inner());
    let mut found = false;
    list.retain(|w| {
        if let Some(u) = w.upgrade() && u.is_live() {
            if u.device_key() == device_key {
                found = true;
            }
            true
        } else {
            false
        }
    });
    found
}

/// Outcome of off-thread budgeted tail publication during `Image::finish_from_worker`.
pub(crate) struct BudgetDecodeUploadPlan {
    uploaders: Vec<Arc<dyn GpuImageUploader>>,
    decoded: Arc<Decoded>,
    gpu_only: Option<Arc<GpuOnlyImage>>,
    generation: u64,
    any_tail_published: bool,
    head_mips: usize,
    head_bytes: u64,
}

/// Runs on the background decode worker BEFORE `State::decoded` is published (so `is_ready()` and
/// `Image::wait()` turn true only after the tail is drawable in VRAM on every live device).
pub(crate) fn publish_budget_tails_on_decode(
    state: &Arc<State>,
    decoded: &Arc<Decoded>,
    gpu_only: Option<&Arc<GpuOnlyImage>>,
) -> Option<BudgetDecodeUploadPlan> {
    if !crate::residency::gpu_budget_active() {
        return None;
    }
    let uploaders = live_uploaders(None);
    if uploaders.is_empty() {
        return None;
    }
    let base_size = decoded.size()?;
    let mip_count = decoded.mip_count();
    let generation = state.pixels.inner.generation.load(Ordering::Acquire);
    let head_mips = crate::residency::head_mip_count(base_size, mip_count);
    let head_bytes = if let Some(blocks) = decoded.blocks.as_deref() {
        crate::residency::block_head_bytes(blocks.format, blocks.size, blocks.mip_count())
    } else {
        crate::residency::rgba_head_bytes(base_size, mip_count)
    };
    let payload = GpuUploadPayload::new(
        state,
        generation,
        Arc::clone(decoded),
        gpu_only.cloned(),
        false,
    );
    let mut any_tail_published = false;
    for uploader in &uploaders {
        if uploader.publish_tail_sync(&payload) {
            any_tail_published = true;
        }
    }
    Some(BudgetDecodeUploadPlan {
        uploaders,
        decoded: Arc::clone(decoded),
        gpu_only: gpu_only.cloned(),
        generation,
        any_tail_published,
        head_mips,
        head_bytes,
    })
}

/// Starts off-thread head uploads right after `State::decoded` is published (with `wake_cache:
/// false` so each image wakes the app once when its tail becomes drawable), or releases CPU pixels
/// immediately for tail-only `gpu_only` images.
pub(crate) fn start_budget_heads_after_decode(state: &Arc<State>, plan: BudgetDecodeUploadPlan) {
    if plan.head_mips == 0 {
        if plan.any_tail_published
            && let Some(gpu_only) = &plan.gpu_only
        {
            gpu_only.release_cpu(&plan.decoded);
        }
        return;
    }
    if !state.gpu.warm_requested() && !crate::residency::can_retain_undrawn_head(plan.head_bytes) {
        return;
    }
    for uploader in plan.uploaders {
        let key = uploader.device_key();
        if !state.gpu.try_begin_upload(key, plan.generation) {
            continue;
        }
        let payload = GpuUploadPayload::new(
            state,
            plan.generation,
            Arc::clone(&plan.decoded),
            plan.gpu_only.clone(),
            !plan.any_tail_published,
        );
        if !uploader.enqueue(payload) {
            state.gpu.cancel_upload(key, plan.generation);
        }
    }
}

/// Enqueues an off-UI-thread GPU upload for decoded still `state` on `target_device` (or all live
/// registered devices when `None`). Returns `true` if resident, already in flight, or newly queued.
pub(crate) fn dispatch_gpu_upload(state: &Arc<State>, target_device: Option<u64>) -> bool {
    dispatch_gpu_upload_inner(state, target_device, true)
}

fn dispatch_gpu_upload_inner(
    state: &Arc<State>,
    target_device: Option<u64>,
    wake_cache: bool,
) -> bool {
    let Some(Ok(slot)) = state.decoded.get() else {
        return false;
    };
    let uploaders = live_uploaders(target_device);
    if uploaders.is_empty() {
        return false;
    }
    let generation = state.pixels.inner.generation.load(Ordering::Acquire);
    let mut any_active = false;
    let mut pending_uploaders = Vec::new();
    for uploader in uploaders {
        let key = uploader.device_key();
        if state.gpu.is_resident_or_in_flight(key, generation) {
            any_active = true;
        } else {
            pending_uploaders.push(uploader);
        }
    }
    if pending_uploaders.is_empty() {
        return any_active;
    }
    let (decoded, gpu_only) = match slot {
        DecodedSlot::Retained(decoded) => {
            if decoded.motion.is_some() || !decoded.is_non_empty() {
                return any_active;
            }
            (Arc::clone(decoded), None)
        }
        DecodedSlot::GpuOnly(handle) => match handle.snapshot() {
            Some(decoded) if decoded.motion.is_none() && decoded.is_non_empty() => {
                (decoded, Some(Arc::clone(handle)))
            }
            _ => {
                state.gpu.note_pending_reload(target_device);
                handle.request_reload();
                return any_active;
            }
        },
    };
    for uploader in pending_uploaders {
        let key = uploader.device_key();
        if !state.gpu.try_begin_upload(key, generation) {
            any_active = true;
            continue;
        }
        let payload = GpuUploadPayload::new(
            state,
            generation,
            Arc::clone(&decoded),
            gpu_only.clone(),
            wake_cache,
        );
        if uploader.enqueue(payload) {
            any_active = true;
        } else {
            state.gpu.cancel_upload(key, generation);
        }
    }
    any_active
}

/// Dispatches an off-UI-thread GPU upload for a `Pixels` handle owned by an `ImageCache` `State`.
pub(crate) fn dispatch_gpu_upload_for_pixels(
    pixels: &crate::Pixels,
    target_device: u64,
) -> bool {
    let Some(state) = pixels.image_state() else {
        return false;
    };
    dispatch_gpu_upload(&state, Some(target_device))
}

/// Dispatches an off-UI-thread device-tail-pool upload for a specific `<= 64 px` mip `level` of
/// `pixels` on `target_device` so smaller tail mips never upload on the UI thread (#6505).
pub(crate) fn dispatch_gpu_tail_level_for_pixels(
    pixels: &crate::Pixels,
    target_device: u64,
    level: usize,
) -> bool {
    let Some(state) = pixels.image_state() else {
        return false;
    };
    let Some(Ok(slot)) = state.decoded.get() else {
        return false;
    };
    let generation = state.pixels.inner.generation.load(Ordering::Acquire);
    if state.gpu.has_live_tail_level(target_device, generation, level) {
        return true;
    }
    let uploaders = live_uploaders(Some(target_device));
    let Some(uploader) = uploaders.into_iter().next() else {
        return false;
    };
    let (decoded, gpu_only) = match slot {
        DecodedSlot::Retained(decoded) => {
            if decoded.motion.is_some() || !decoded.is_non_empty() {
                return false;
            }
            (Arc::clone(decoded), None)
        }
        DecodedSlot::GpuOnly(handle) => match handle.snapshot() {
            Some(decoded) if decoded.motion.is_none() && decoded.is_non_empty() => {
                (decoded, Some(Arc::clone(handle)))
            }
            _ => return false,
        },
    };
    if !state.gpu.try_begin_tail_upload(target_device, generation, level) {
        return true;
    }
    let payload = GpuUploadPayload::new_tail_level(&state, generation, decoded, gpu_only, level);
    if uploader.enqueue(payload) {
        true
    } else {
        state.gpu.cancel_tail_upload(target_device, generation, level);
        false
    }
}