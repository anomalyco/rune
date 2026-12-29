//! Process-wide D3D12 adapter/device registry (`adapter_luid`, `on_adapter_luid`,
//! `wait_adapter_luid`, `presenting_device`, `wait_presenting_device`) and internal Media
//! Foundation decoded-frame handles (`DecodedPlanes`, `VideoFences`, `release_decoded`).

#![allow(unsafe_code)]

use rune_gpu::win_com::{ID3D12CommandQueue, ID3D12Device, ID3D12Fence, ID3D12Resource};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;

/// Synchronization and lifetime hook for a native D3D12 Media Foundation decoder sample
/// (`IMFD3D12SynchronizationObjectCommands`) sampled directly without a ring copy.
#[doc(hidden)]
pub trait D3d12SampleSync: Send + Sync {
    /// Enqueues the decoder-ready wait on `queue` before Rune samples the resource.
    fn enqueue_ready_wait(&self, queue: &ID3D12CommandQueue) -> Result<(), String>;
    /// Records `queue` after a submission sampling this resource is queued so the sample can
    /// enqueue its release when the last `Arc<DecodedPlanes>` drops after GPU completion.
    fn note_submitted(&self, queue: &ID3D12CommandQueue);
}

/// One NV12 or P010 picture Rune's video decoder (`video::windows`) decoded into either a shared
/// ring texture or a direct D3D12 Media Foundation sample on Rune's D3D12 device. Rune samples its
/// two planes in place (`with_plane_slice`): no copy.
#[doc(hidden)]
pub struct DecodedPlanes {
    pub resource: ID3D12Resource,
    /// Coded resource dimensions `[width, height]` in pixels.
    pub size: [u32; 2],
    pub format: crate::native_surface::Format,
    /// Optional clean-aperture crop inside `size` (used by direct D3D12 decoder surfaces whose
    /// coded dimensions include alignment padding, such as `1920x1088` for `1080p`).
    pub crop: Option<crate::frame::CropRect>,
    /// Shared-ring ready/release fence pair; `None` for external same-device [`super::D3d12Frame`]
    /// frames that synchronize through `d3d12_sync` (or are already complete on push).
    pub fences: Option<Arc<VideoFences>>,
    /// Present for direct D3D12 Media Foundation samples; replaces `fences` wait/signal and keeps
    /// the underlying `IMFSample` alive until every GPU submission sampling it completes.
    pub d3d12_sync: Option<Arc<dyn D3d12SampleSync>>,
    /// The raw `ID3D12Device` the resource and fences were opened on.
    pub device: usize,
}

/// Applies an optional clean-aperture crop rectangle to a `Source::Decoded` frame.
pub(crate) fn apply_decoded_crop(
    frame: &mut crate::native_surface::Frame,
    crop: Option<crate::frame::CropRect>,
) {
    if let Some(crop) = crop
        && let Ok(display) = frame.meta.display.with_crop(crop)
    {
        frame.meta.display = display;
    }
}

/// A decoder's two fences on Rune's D3D12 device: it signals `ready` once a picture is written;
/// Rune waits on it before drawing the picture and signals `release` with the same value after
/// the submission that drew it, when the decoder may write that texture again.
#[doc(hidden)]
pub struct VideoFences {
    pub ready: ID3D12Fence,
    pub release: ID3D12Fence,
}

/// The D3D12 device of the last window Rune made with D3D12, which video decoders open their
/// textures on.
static DEVICE: Mutex<Option<ID3D12Device>> = Mutex::new(None);

/// Returns a cloned handle to the [`ID3D12Device`] of the last window Rune created with D3D12, or
/// `None` before a D3D12 window is created or while a removed device awaits replacement.
///
/// External same-device decoders (such as FFmpeg D3D12VA) allocate their `NV12`/`P010` output
/// textures and ready fences on this device and deliver them via [`super::D3d12Frame`]. Pair with
/// [`device_generation`] to detect device replacement after TDR.
pub fn presenting_device() -> Option<ID3D12Device> {
    crate::native_surface::lock::lock(&DEVICE).clone()
}

/// Blocks the calling thread until a presenting D3D12 device is registered or `timeout` elapses.
///
/// Returns immediately via [`presenting_device`] when a device is already registered, or `None`
/// when none is registered and `timeout` is [`Duration::ZERO`]. Wakes whenever Rune registers a
/// new presenting device, including same-LUID TDR recovery.
pub fn wait_presenting_device(timeout: Duration) -> Option<ID3D12Device> {
    if let Some(device) = presenting_device() {
        return Some(device);
    }
    ADAPTER_LUID.wait_until(timeout, |_| presenting_device())
}

/// Forgets the last window's device once it is removed. Decoders opening a clip then wait for
/// the next one (`presenting_device` is None until a window notes it).
pub(crate) fn release_removed_device() {
    let mut device = crate::native_surface::lock::lock(&DEVICE);
    // SAFETY: a plain query on a device this slot holds.
    if device.as_ref().is_some_and(|d| unsafe { d.GetDeviceRemovedReason() }.is_err()) {
        *device = None;
    }
}

/// Counts the windows' D3D12 devices Rune made: it moves when one replaces a lost one, so what
/// was opened on the old device (a decoder's textures and fences) is opened again.
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Monotonic generation counter incremented whenever Rune registers a presenting D3D12 device
/// (including replacement after device removal / TDR).
///
/// Sample this before calling [`presenting_device`] when opening an external decoder, and recreate
/// the decoder when the counter changes.
pub fn device_generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}

type AdapterLuidListener = Arc<dyn Fn((i32, u32)) + Send + Sync>;

#[derive(Default)]
struct NotifyInner {
    last_published: u64,
    listeners: Vec<AdapterLuidListener>,
}

#[derive(Default)]
struct NotifyState {
    inner: Mutex<NotifyInner>,
    cv: Condvar,
}

/// Listener snapshot cloned under `NotifyState::inner` to invoke after releasing internal and
/// caller locks (such as `GPU_INIT`).
#[must_use = "dispatch pending adapter notifications after releasing caller locks"]
pub(crate) struct PendingAdapterNotify {
    luid: (i32, u32),
    listeners: Vec<AdapterLuidListener>,
}

impl PendingAdapterNotify {
    pub(crate) fn dispatch(self) {
        for listener in self.listeners {
            invoke_listener(&listener, self.luid);
        }
    }
}

/// Encapsulates the packed adapter LUID (`0` means unset) with its lazily initialized notification
/// state. Reads via [`Self::get`] load `luid` (`Acquire`, written before `after_store` so
/// `device_generation()`-first readers detect concurrent replacements), while [`Self::wait`]'s
/// lock-free fast path loads `committed` (`Acquire`, written after `after_store`) so waiters never
/// return a new LUID before its paired device replacement and generation increment complete.
/// [`Self::commit`], [`Self::subscribe`], and [`Self::wait`]'s slow path serialize through
/// `NotifyState::inner`.
struct AdapterLuidSlot {
    luid: AtomicU64,
    committed: AtomicU64,
    notify: OnceLock<NotifyState>,
}

impl AdapterLuidSlot {
    const fn new() -> Self {
        Self {
            luid: AtomicU64::new(0),
            committed: AtomicU64::new(0),
            notify: OnceLock::new(),
        }
    }

    fn state(&self) -> &NotifyState {
        self.notify.get_or_init(NotifyState::default)
    }

    fn get(&self) -> Option<(i32, u32)> {
        unpack_luid(self.luid.load(Ordering::Acquire))
    }

    #[cfg(test)]
    fn commit<T>(
        &self,
        high: i32,
        low: u32,
        on_lock: impl FnOnce() -> T,
        after_store: impl FnOnce(),
    ) -> (T, Option<PendingAdapterNotify>) {
        self.commit_inner(high, low, || (on_lock(), false), after_store)
    }

    /// Runs `on_lock`, publishes a distinct non-zero LUID (`Release`), runs `after_store`, stores
    /// `committed` (`Release`), wakes blocked waiters (also when `on_lock` reports a wake-worthy
    /// transition such as same-LUID TDR device recovery), and clones listeners under
    /// `NotifyState::inner`. Returns the retired value from `on_lock` and any listener snapshot
    /// after dropping the lock so neither is dropped or invoked while `NotifyState::inner` is
    /// held.
    fn commit_inner<T>(
        &self,
        high: i32,
        low: u32,
        on_lock: impl FnOnce() -> (T, bool),
        after_store: impl FnOnce(),
    ) -> (T, Option<PendingAdapterNotify>) {
        let packed = pack_luid(high, low);
        let state = self.state();
        let mut inner = crate::native_surface::lock::lock(&state.inner);
        let (retired, wake_waiters) = on_lock();
        let changed = packed != 0 && inner.last_published != packed;
        if changed {
            inner.last_published = packed;
            self.luid.store(packed, Ordering::Release);
        }
        after_store();
        if changed {
            self.committed.store(packed, Ordering::Release);
        }
        if changed || wake_waiters {
            // Wake `wait_adapter_luid` and `wait_presenting_device` waiters right away while still
            // holding `NotifyState::inner`; `Condvar::notify_all` takes no caller locks. Callbacks
            // stay deferred until the caller drops `GPU_INIT` and calls dispatch.
            state.cv.notify_all();
        }
        let pending = (changed && !inner.listeners.is_empty()).then(|| PendingAdapterNotify {
            luid: (high, low),
            listeners: inner.listeners.clone(),
        });
        drop(inner);
        (retired, pending)
    }

    fn subscribe(&self, listener: AdapterLuidListener) {
        let current = {
            let mut inner = crate::native_surface::lock::lock(&self.state().inner);
            inner.listeners.push(Arc::clone(&listener));
            inner.last_published
        };
        if let Some(luid) = unpack_luid(current) {
            invoke_listener(&listener, luid);
        }
    }

    fn wait(&self, timeout: Duration) -> Option<(i32, u32)> {
        if let Some(luid) = unpack_luid(self.committed.load(Ordering::Acquire)) {
            return Some(luid);
        }
        self.wait_until(timeout, |inner| unpack_luid(inner.last_published))
    }

    fn wait_until<T>(
        &self,
        timeout: Duration,
        mut ready: impl FnMut(&NotifyInner) -> Option<T>,
    ) -> Option<T> {
        if timeout.is_zero() {
            return None;
        }
        let deadline = rune_core::time::now().checked_add(timeout);
        let state = self.state();
        let mut inner = crate::native_surface::lock::lock(&state.inner);
        loop {
            if let Some(value) = ready(&inner) {
                return Some(value);
            }
            inner = match deadline {
                Some(deadline) => {
                    let remaining = deadline.saturating_duration_since(rune_core::time::now());
                    if remaining.is_zero() {
                        return None;
                    }
                    state
                        .cv
                        .wait_timeout(inner, remaining)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0
                }
                None => state
                    .cv
                    .wait(inner)
                    .unwrap_or_else(PoisonError::into_inner),
            };
        }
    }
}

fn pack_luid(high: i32, low: u32) -> u64 {
    (u64::from(high as u32) << 32) | u64::from(low)
}

fn unpack_luid(packed: u64) -> Option<(i32, u32)> {
    (packed != 0).then_some(((packed >> 32) as i32, packed as u32))
}

fn invoke_listener(listener: &AdapterLuidListener, luid: (i32, u32)) {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| listener(luid))).ok();
}

static ADAPTER_LUID: AdapterLuidSlot = AdapterLuidSlot::new();

/// The LUID (`HighPart`, `LowPart`) of the adapter Rune last made a window's device on, once it
/// has made one with D3D12: a producer of shared textures renders on it so Rune can open them.
/// Chromium takes it as `--use-adapter-luid=HIGH,LOW`.
///
/// Lock-free (`Ordering::Acquire`); returns `None` until a non-zero adapter LUID is published.
pub fn adapter_luid() -> Option<(i32, u32)> {
    ADAPTER_LUID.get()
}

/// Registers `f` to run whenever Rune publishes a transition to a different non-zero D3D12
/// adapter LUID.
///
/// If a non-zero LUID is already published when registering, `f` runs once immediately on the
/// calling thread with that LUID. Transitions clone the listener snapshot under the internal mutex
/// and invoke `f` once afterward, strictly outside both internal locks and `GPU_INIT`, so `f` may
/// safely call [`adapter_luid`], [`on_adapter_luid`], [`wait_adapter_luid`], or query adapters
/// without deadlocking. Panics are caught with `std::panic::catch_unwind` (when built with
/// unwinding; `panic = "abort"` still aborts) so later listeners still run.
///
/// Because callbacks execute outside locks, a transition notification on another thread may run
/// concurrently or out of order with a late subscriber's initial delivery (or another transition);
/// callers wanting the latest value should read [`adapter_luid`]. Repeated notes with the same
/// LUID or `(0, 0)` are ignored. Listeners remain registered for the lifetime of the process.
pub fn on_adapter_luid(f: impl Fn((i32, u32)) + Send + Sync + 'static) {
    ADAPTER_LUID.subscribe(Arc::new(f));
}

/// Blocks the calling thread until a non-zero D3D12 adapter LUID is published or `timeout`
/// elapses.
///
/// Returns immediately via the lock-free fast path once a non-zero adapter LUID and its paired
/// device generation are committed, even when `timeout` is [`Duration::ZERO`]. Returns `None` if
/// `timeout` expires first.
pub fn wait_adapter_luid(timeout: Duration) -> Option<(i32, u32)> {
    ADAPTER_LUID.wait(timeout)
}

/// Remembers `device`'s adapter for [`adapter_luid`], [`on_adapter_luid`], [`wait_adapter_luid`],
/// and [`wait_presenting_device`]; nothing off D3D12.
///
/// Serializes `DEVICE` replacement, `ADAPTER_LUID` publication (`Release`), `GENERATION` bump
/// (`AcqRel`), post-generation `committed` publication (`Release`), `Condvar::notify_all`
/// (including `None -> Some` device transitions during same-LUID TDR recovery), and listener
/// snapshot cloning under `NotifyState::inner`
/// (lock order: `GPU_INIT` -> `NotifyState::inner` -> `DEVICE`), dropping the previous
/// `ID3D12Device` outside both mutexes. Callers holding `GPU_INIT` must dispatch the returned
/// [`PendingAdapterNotify`] only after dropping `GPU_INIT`.
pub(crate) fn note_adapter(device: &rune_gpu::Device) -> Option<PendingAdapterNotify> {
    let (Some(raw_dev), Some(luid)) = (device.try_raw_d3d12_device(), device.try_adapter_luid()) else {
        return None;
    };
    let (prev_device, pending) = ADAPTER_LUID.commit_inner(
        luid.HighPart,
        luid.LowPart,
        || {
            let mut slot = crate::native_surface::lock::lock(&DEVICE);
            let prev = slot.replace(raw_dev.clone());
            let became_some = prev.is_none();
            (prev, became_some)
        },
        || {
            // Advance `GENERATION` after updating `DEVICE` and `ADAPTER_LUID` (still under
            // `NotifyState::inner`) so readers sampling `device_generation()` first detect
            // concurrent replacements and subscribers never see a new LUID with an old generation
            // or device.
            GENERATION.fetch_add(1, Ordering::AcqRel);
        },
    );
    drop(prev_device);
    pending
}

/// After the submission that drew a decoded picture: signals the shared-ring release fence, or
/// records the consumer command queue for a direct D3D12 sample so it releases on final retire.
pub(crate) fn release_decoded(queue: &rune_gpu::Queue, planes: &DecodedPlanes, value: u64) {
    if let Some(sync) = &planes.d3d12_sync {
        if let Some(raw_q) = queue.try_raw_d3d12_queue() {
            sync.note_submitted(raw_q);
        }
        return;
    }
    if let Some(fences) = &planes.fences {
        queue.signal_d3d12_fence(&fences.release, value).ok();
    }
}

#[cfg(test)]
#[path = "device_tests.rs"]
mod tests;
