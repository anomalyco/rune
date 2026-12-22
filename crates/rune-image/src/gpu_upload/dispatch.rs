//! Global off-UI-thread GPU uploader registry, budgeted decode-worker tail publication, and
//! head-upload dispatch for [`super`].

use std::sync::atomic::{AtomicU64, Ordering};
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
    /// Notifies the worker that `slots` were just unpinned by an atlas so it can refresh their
    /// recency and immediately trim unpinned resident entries above its soft limit.
    #[doc(hidden)]
    fn on_slots_unpinned(&self, _slots: &[Arc<super::GpuResidentSlot>]) {}
}

static UPLOADERS: Mutex<Vec<Weak<dyn GpuImageUploader>>> = Mutex::new(Vec::new());

/// Monotonic generation bumped whenever live uploader registration, test allowlists, or exclusive
/// test-scope isolation changes so rejected tail jobs only re-flush when eligibility changed.
static UPLOADER_GEN: AtomicU64 = AtomicU64::new(0);

#[cfg(any(test, feature = "test-hooks"))]
static ALLOWED_UPLOADER_DEVICES: Mutex<Option<Vec<u64>>> = Mutex::new(None);

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
static PENDING_PRE_DEVICE_TAILS: Mutex<Vec<Weak<State>>> = Mutex::new(Vec::new());

/// Test hook: restricts GPU uploader discovery to `devices` while an active test-scope epoch
/// matches (or clears the filter when `None`).
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub fn set_allowed_gpu_uploaders_for_test(devices: Option<&[u64]>) {
    {
        let mut allowed = ALLOWED_UPLOADER_DEVICES
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *allowed = devices.map(|s| s.to_vec());
    }
    UPLOADER_GEN.fetch_add(1, Ordering::AcqRel);
    flush_pending_pre_device_tails();
}

/// Flushes any parked tail publication work when an exclusive `test_scope` exits.
#[cfg(all(any(test, feature = "test-hooks"), not(all(target_arch = "wasm32", target_os = "unknown"))))]
pub(super) fn on_test_scope_exit() {
    UPLOADER_GEN.fetch_add(1, Ordering::AcqRel);
    flush_pending_pre_device_tails();
}

#[cfg(any(test, feature = "test-hooks"))]
enum UploaderFilter {
    Any,
    Only(Vec<u64>),
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    None,
}

#[cfg(any(test, feature = "test-hooks"))]
impl UploaderFilter {
    #[inline]
    fn allows(&self, device_key: u64) -> bool {
        match self {
            Self::Any => true,
            Self::Only(keys) => keys.contains(&device_key),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Self::None => false,
        }
    }
}

#[cfg(all(any(test, feature = "test-hooks"), not(all(target_arch = "wasm32", target_os = "unknown"))))]
fn uploader_filter_for_epoch(epoch: u64) -> UploaderFilter {
    let ae = super::test_scope::active_epoch();
    if ae == 0 {
        return UploaderFilter::Any;
    }
    if epoch != ae {
        return UploaderFilter::None;
    }
    match ALLOWED_UPLOADER_DEVICES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        Some(keys) => UploaderFilter::Only(keys),
        None => UploaderFilter::Any,
    }
}

#[cfg(all(any(test, feature = "test-hooks"), all(target_arch = "wasm32", target_os = "unknown")))]
fn uploader_filter_for_epoch(_epoch: u64) -> UploaderFilter {
    match ALLOWED_UPLOADER_DEVICES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        Some(keys) => UploaderFilter::Only(keys),
        None => UploaderFilter::Any,
    }
}

#[inline]
fn state_epoch(_state: &State) -> u64 {
    #[cfg(all(any(test, feature = "test-hooks"), not(all(target_arch = "wasm32", target_os = "unknown"))))]
    {
        _state.test_gpu_epoch
    }
    #[cfg(not(all(any(test, feature = "test-hooks"), not(all(target_arch = "wasm32", target_os = "unknown")))))]
    {
        0
    }
}

#[cfg(any(test, feature = "test-hooks"))]
#[inline]
fn current_epoch() -> u64 {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        super::test_scope::current_thread_epoch()
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        0
    }
}

/// Registers a weak device uploader handle without flushing deferred pre-device tails, returning
/// `true` when a live uploader was inserted so callers can invoke
/// [`flush_pending_pre_device_tails`] outside locks that completion wakers could re-enter.
pub fn register_gpu_uploader_no_flush(uploader: Weak<dyn GpuImageUploader>) -> bool {
    let key = uploader
        .upgrade()
        .filter(|u| u.is_live())
        .map(|u| u.device_key());
    {
        let mut list = UPLOADERS.lock().unwrap_or_else(|e| e.into_inner());
        list.retain(|w| {
            w.upgrade()
                .is_some_and(|u| u.is_live() && Some(u.device_key()) != key)
        });
        if key.is_some() {
            list.push(uploader);
        }
    }
    if key.is_some() {
        UPLOADER_GEN.fetch_add(1, Ordering::AcqRel);
        true
    } else {
        false
    }
}

/// Registers a weak device uploader handle, pruning any dead entries.
pub fn register_gpu_uploader(uploader: Weak<dyn GpuImageUploader>) {
    if register_gpu_uploader_no_flush(uploader) {
        flush_pending_pre_device_tails();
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
pub(crate) fn live_uploaders(only_device: Option<u64>, epoch: u64) -> Vec<Arc<dyn GpuImageUploader>> {
    #[cfg(any(test, feature = "test-hooks"))]
    let filter = uploader_filter_for_epoch(epoch);
    #[cfg(not(any(test, feature = "test-hooks")))]
    let _ = epoch;
    let mut list = UPLOADERS.lock().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::new();
    list.retain(|w| {
        if let Some(u) = w.upgrade() && u.is_live() {
            #[cfg(any(test, feature = "test-hooks"))]
            let ok = filter.allows(u.device_key());
            #[cfg(not(any(test, feature = "test-hooks")))]
            let ok = true;
            if ok && only_device.is_none_or(|k| u.device_key() == k) {
                out.push(u);
            }
            true
        } else {
            false
        }
    });
    out
}

/// Notifies any live uploader for `device_key` that `slots` were just unpinned so it can trim
/// unpinned resident entries above its soft limit immediately.
pub(crate) fn notify_slots_unpinned(
    device_key: u64,
    epoch: u64,
    slots: &[Arc<super::GpuResidentSlot>],
) {
    if slots.is_empty() {
        return;
    }
    for uploader in live_uploaders(Some(device_key), epoch) {
        uploader.on_slots_unpinned(slots);
    }
}

/// Returns `true` when at least one live off-thread GPU uploader is registered for `epoch`.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn has_any_live_uploader_for_epoch(epoch: u64) -> bool {
    #[cfg(any(test, feature = "test-hooks"))]
    let filter = uploader_filter_for_epoch(epoch);
    #[cfg(not(any(test, feature = "test-hooks")))]
    let _ = epoch;
    let mut list = UPLOADERS.lock().unwrap_or_else(|e| e.into_inner());
    let mut found = false;
    list.retain(|w| {
        if let Some(u) = w.upgrade() && u.is_live() {
            #[cfg(any(test, feature = "test-hooks"))]
            let ok = filter.allows(u.device_key());
            #[cfg(not(any(test, feature = "test-hooks")))]
            let ok = true;
            if ok {
                found = true;
            }
            true
        } else {
            false
        }
    });
    found
}

/// Returns `true` when at least one live off-thread GPU uploader is registered.
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), not(any(test, feature = "test-hooks"))))]
pub(crate) fn has_any_live_uploader() -> bool {
    has_any_live_uploader_for_epoch(0)
}

/// Parks `state` in `PENDING_PRE_DEVICE_TAILS` without immediately flushing (used when every
/// currently registered uploader rejected tail publication so we wait for a new/recovered uploader
/// or budget clear instead of busy-spinning). Returns `false` when `state` already has no live
/// strong references.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn park_pending_tail_no_flush(state: Weak<State>) -> bool {
    if state.strong_count() == 0 {
        return false;
    }
    // Register before enqueueing (outside the mutex) so later flushes always find `DECODE_HOOKS`,
    // including direct `finish_from_worker` / `run_publish_tail_job` callers without `ImageCache`.
    rune_core::render_used::mark_image();
    crate::decode::register_decode_hooks();
    let mut pending = PENDING_PRE_DEVICE_TAILS.lock().unwrap_or_else(|e| e.into_inner());
    pending.retain(|w| w.strong_count() > 0);
    if state.strong_count() == 0 {
        return false;
    }
    if !pending.iter().any(|w| Weak::ptr_eq(w, &state)) {
        pending.push(state);
    }
    true
}

/// Records `state` as awaiting device tail publication after observing no eligible live uploader,
/// unconditionally rechecking after parking so a concurrent uploader registration, allowlist
/// update, or budget clear can never leave `state` stranded without a wake-up.
///
/// Callers must drop all worker-held strong `Arc<State>` references (including followers) before
/// calling this, because an immediate synchronous flush invokes completion wakers inline.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn defer_pre_device_tail(state: Weak<State>) {
    if !park_pending_tail_no_flush(state.clone()) {
        return;
    }
    let should_flush = state
        .upgrade()
        .is_some_and(|s| !s.gpu_budget_active() || s.has_any_live_uploader());
    if should_flush {
        flush_pending_pre_device_tails();
    }
}

/// Records `state` after every live uploader rejected tail publication, flushing only if the
/// budget cleared or uploader eligibility changed (`UPLOADER_GEN != rejected_gen`) since the
/// attempt so a perpetually rejecting uploader never busy-spins.
///
/// Callers must drop all worker-held strong `Arc<State>` references (including followers) before
/// calling this, because an immediate synchronous flush invokes completion wakers inline.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn defer_rejected_tail(state: Weak<State>, rejected_gen: u64) {
    if !park_pending_tail_no_flush(state.clone()) {
        return;
    }
    let should_flush = state
        .upgrade()
        .is_some_and(|s| !s.gpu_budget_active() || UPLOADER_GEN.load(Ordering::Acquire) != rejected_gen);
    if should_flush {
        flush_pending_pre_device_tails();
    }
}

/// Called when `ImageCache::set_gpu_budget(None)` clears the global budget so any images decoded
/// before device registration become ready and wake immediately.
pub(crate) fn on_budget_cleared() {
    flush_pending_pre_device_tails();
}

/// Schedules off-thread tail publication for a synchronously decoded image (`Blocks` or inline
/// `Rgba <= 64x64`) under an active GPU budget, or defers until the first live uploader registers.
pub(crate) fn schedule_tail_publish_or_defer(state: Weak<State>) {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        let Some(st) = state.upgrade() else {
            return;
        };
        if !st.gpu_budget_active() {
            finalize_ready_without_tail(st);
            return;
        }
        let has_uploader = st.has_any_live_uploader();
        drop(st);
        if has_uploader {
            if !crate::decode::publish_tail_later(state.clone())
                && let Some(st) = state.upgrade()
            {
                finalize_ready_without_tail(st);
            }
        } else {
            defer_pre_device_tail(state);
        }
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    let _ = state;
}

/// Flushes any deferred pre-device GPU tail publications once a live uploader is registered.
#[inline]
pub fn flush_pending_pre_device_tails() {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    if rune_core::render_used::image_used() {
        flush_pending_pre_device_tails_cold();
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[cold]
#[inline(never)]
fn flush_pending_pre_device_tails_cold() {
    loop {
        let batch = {
            let mut pending = PENDING_PRE_DEVICE_TAILS.lock().unwrap_or_else(|e| e.into_inner());
            if pending.is_empty() {
                return;
            }
            std::mem::take(&mut *pending)
        };
        let mut requeue = Vec::new();
        for weak in batch {
            let Some(state) = weak.upgrade() else {
                continue;
            };
            if !state.gpu_budget_active() {
                finalize_ready_without_tail(state);
                continue;
            }
            if !state.has_any_live_uploader() {
                drop(state);
                requeue.push(weak);
                continue;
            }
            drop(state);
            if !crate::decode::publish_tail_later(weak.clone())
                && let Some(state) = weak.upgrade()
            {
                finalize_ready_without_tail(state);
            }
        }
        if requeue.is_empty() {
            return;
        }
        {
            let mut pending = PENDING_PRE_DEVICE_TAILS.lock().unwrap_or_else(|e| e.into_inner());
            for weak in &requeue {
                if weak.strong_count() > 0 && !pending.iter().any(|w| Weak::ptr_eq(w, weak)) {
                    pending.push(weak.clone());
                }
            }
        }
        // Recheck strictly AFTER republishing `requeue` so a budget clear or uploader change
        // racing with the requeue window triggers an immediate follow-up flush.
        let retry = requeue.into_iter().any(|weak| {
            weak.upgrade()
                .is_some_and(|s| !s.gpu_budget_active() || s.has_any_live_uploader())
        });
        if !retry {
            return;
        }
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn finalize_ready_without_tail(state: Arc<State>) {
    let Some(notify) = state.begin_ready_notify() else {
        return;
    };
    let has_mips = matches!(state.decoded.get(), Some(Ok(_)));
    if has_mips && state.gpu.warm_requested() {
        let _queued = dispatch_gpu_upload(&state, None);
    }
    let pixels = has_mips.then(|| crate::image::PendingPixels::from_state(&state));
    let (followers, first_panic) = crate::Image::new(Arc::clone(&state)).drain_followers_pending();
    let waker = state.waker.clone();
    drop(state);
    crate::image::PendingReady::new(notify, pixels, followers, first_panic)
        .complete(waker.as_ref());
}

/// Runs off the UI thread on a decode worker to publish a deferred image's device-shared tail,
/// flip `State::ready = true`, drain any KTX2 followers, and wake the cache once.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn run_publish_tail_job(state: Arc<State>) {
    if state.is_ready() {
        return;
    }
    if !state.gpu_budget_active() {
        finalize_ready_without_tail(state);
        return;
    }
    let snapshot = match state.decoded.get() {
        Some(Ok(DecodedSlot::Retained(d))) if d.motion.is_none() && d.is_non_empty() => {
            Some((Arc::clone(d), None))
        }
        Some(Ok(DecodedSlot::Swappable(s))) => {
            let d = s.current();
            (d.motion.is_none() && d.is_non_empty()).then_some((d, None))
        }
        Some(Ok(DecodedSlot::GpuOnly(h))) => h
            .snapshot()
            .filter(|d| d.motion.is_none() && d.is_non_empty())
            .map(|d| (d, Some(Arc::clone(h)))),
        _ => None,
    };
    let Some((decoded, gpu_only)) = snapshot else {
        finalize_ready_without_tail(state);
        return;
    };
    let plan = match publish_budget_tails_on_decode(&state, &decoded, gpu_only.as_ref()) {
        BudgetTailPublish::Published(plan) => plan,
        BudgetTailPublish::NotBudgeted => {
            drop(gpu_only);
            drop(decoded);
            finalize_ready_without_tail(state);
            return;
        }
        BudgetTailPublish::NoUploader => {
            let weak = Arc::downgrade(&state);
            drop(gpu_only);
            drop(decoded);
            drop(state);
            defer_pre_device_tail(weak);
            return;
        }
        BudgetTailPublish::Rejected(rejected_gen) => {
            let weak = Arc::downgrade(&state);
            drop(gpu_only);
            drop(decoded);
            drop(state);
            defer_rejected_tail(weak, rejected_gen);
            return;
        }
    };
    let Some(notify) = state.begin_ready_notify() else {
        return;
    };
    start_budget_heads_after_decode(&state, plan);
    let pixels = Some(crate::image::PendingPixels::from_state(&state));
    let (followers, first_panic) = crate::Image::new(Arc::clone(&state)).drain_followers_pending();
    let waker = state.waker.clone();
    drop(gpu_only);
    drop(decoded);
    drop(state);
    crate::image::PendingReady::new(notify, pixels, followers, first_panic)
        .complete(waker.as_ref());
}

/// Returns `true` when `device_key` currently has a live registered off-thread GPU uploader.
pub(crate) fn has_live_uploader(device_key: u64) -> bool {
    #[cfg(any(test, feature = "test-hooks"))]
    let filter = uploader_filter_for_epoch(current_epoch());
    let mut list = UPLOADERS.lock().unwrap_or_else(|e| e.into_inner());
    let mut found = false;
    list.retain(|w| {
        if let Some(u) = w.upgrade() && u.is_live() {
            #[cfg(any(test, feature = "test-hooks"))]
            let ok = filter.allows(u.device_key());
            #[cfg(not(any(test, feature = "test-hooks")))]
            let ok = true;
            if ok && u.device_key() == device_key {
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

/// Result of attempting off-thread budgeted tail publication during decode or deferred retry.
#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
pub(crate) enum BudgetTailPublish {
    Published(BudgetDecodeUploadPlan),
    NotBudgeted,
    NoUploader,
    Rejected(u64),
}

/// Runs on the background decode worker BEFORE `State::decoded` is published (so `is_ready()` and
/// `Image::wait()` turn true only after the tail is drawable in VRAM on every live device).
pub(crate) fn publish_budget_tails_on_decode(
    state: &Arc<State>,
    decoded: &Arc<Decoded>,
    gpu_only: Option<&Arc<GpuOnlyImage>>,
) -> BudgetTailPublish {
    if !state.gpu_budget_active() {
        return BudgetTailPublish::NotBudgeted;
    }
    let gen_before = UPLOADER_GEN.load(Ordering::Acquire);
    let uploaders = live_uploaders(None, state_epoch(state));
    if uploaders.is_empty() {
        return BudgetTailPublish::NoUploader;
    }
    let Some(base_size) = decoded.size() else {
        return BudgetTailPublish::NotBudgeted;
    };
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
    let has_tail_level = crate::residency::first_tail_level(base_size, mip_count).is_some();
    let mut any_tail_published = false;
    if has_tail_level {
        for uploader in &uploaders {
            if uploader.publish_tail_sync(&payload) {
                any_tail_published = true;
            }
        }
        if !any_tail_published {
            return BudgetTailPublish::Rejected(gen_before);
        }
    }
    BudgetTailPublish::Published(BudgetDecodeUploadPlan {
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
    let uploaders = live_uploaders(target_device, state_epoch(state));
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
        DecodedSlot::Swappable(swappable) => {
            let decoded = swappable.current();
            if decoded.motion.is_some() || !decoded.is_non_empty() {
                return any_active;
            }
            (decoded, None)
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
    let uploaders = live_uploaders(Some(target_device), state_epoch(&state));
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
        DecodedSlot::Swappable(swappable) => {
            let decoded = swappable.current();
            if decoded.motion.is_some() || !decoded.is_non_empty() {
                return false;
            }
            (decoded, None)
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