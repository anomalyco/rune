//! Process-wide D3D12 adapter/device registry (`adapter_luid`, `on_adapter_luid`,
//! `wait_adapter_luid`, `presenting_device`) and internal Media Foundation decoded-frame handles
//! (`DecodedPlanes`, `VideoFences`, `release_decoded`).

#![allow(unsafe_code)]

use rune_gpu::win_com::{ID3D12Device, ID3D12Fence, ID3D12Resource};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;

/// One NV12 picture Rune's video decoder (`video::windows`) wrote into a shared texture it opened
/// on Rune's D3D12 device. Rune samples its two planes in place (`with_plane_slice`): no copy.
#[doc(hidden)]
pub struct DecodedPlanes {
    pub resource: ID3D12Resource,
    pub size: [u32; 2],
    pub fences: Arc<VideoFences>,
    /// The raw `ID3D12Device` the resource and fences were opened on.
    pub device: usize,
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

#[doc(hidden)]
pub fn presenting_device() -> Option<ID3D12Device> {
    crate::native_surface::lock::lock(&DEVICE).clone()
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

#[doc(hidden)]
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

struct PendingNotify {
    luid: (i32, u32),
    listeners: Vec<AdapterLuidListener>,
}

/// Encapsulates the packed adapter LUID (`0` means unset) with its lazily initialized notification
/// state. Reads via [`Self::get`] stay lock-free (`Acquire`), while [`Self::store`],
/// [`Self::subscribe`], and [`Self::wait`] serialize through `NotifyState::inner` so subscribers
/// and waiters never miss a publication or receive duplicates for a single transition.
struct AdapterLuidSlot {
    luid: AtomicU64,
    notify: OnceLock<NotifyState>,
}

impl AdapterLuidSlot {
    const fn new() -> Self {
        Self {
            luid: AtomicU64::new(0),
            notify: OnceLock::new(),
        }
    }

    fn state(&self) -> &NotifyState {
        self.notify.get_or_init(NotifyState::default)
    }

    fn get(&self) -> Option<(i32, u32)> {
        unpack_luid(self.luid.load(Ordering::Acquire))
    }

    fn store(&self, high: i32, low: u32) -> Option<PendingNotify> {
        let packed = pack_luid(high, low);
        if packed == 0 {
            return None;
        }
        let listeners = {
            let mut inner = crate::native_surface::lock::lock(&self.state().inner);
            if inner.last_published == packed {
                return None;
            }
            inner.last_published = packed;
            self.luid.store(packed, Ordering::Release);
            inner.listeners.clone()
        };
        Some(PendingNotify {
            luid: (high, low),
            listeners,
        })
    }

    fn dispatch(&self, pending: PendingNotify) {
        // Wake waiters before running callbacks so a slow or panicking listener cannot delay them.
        if let Some(state) = self.notify.get() {
            state.cv.notify_all();
        }
        for listener in pending.listeners {
            invoke_listener(&listener, pending.luid);
        }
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
        if let Some(luid) = self.get() {
            return Some(luid);
        }
        if timeout.is_zero() {
            return None;
        }
        let deadline = rune_core::time::now().checked_add(timeout);
        let state = self.state();
        let mut inner = crate::native_surface::lock::lock(&state.inner);
        loop {
            if let Some(luid) = unpack_luid(inner.last_published) {
                return Some(luid);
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
/// calling thread with that LUID. Notifications run once per transition outside internal locks, so
/// `f` may safely call [`adapter_luid`], [`on_adapter_luid`], or [`wait_adapter_luid`], and panics
/// are caught so later listeners still run. Repeated notes with the same LUID or `(0, 0)` are
/// ignored. Listeners remain registered for the lifetime of the process.
pub fn on_adapter_luid(f: impl Fn((i32, u32)) + Send + Sync + 'static) {
    ADAPTER_LUID.subscribe(Arc::new(f));
}

/// Blocks the calling thread until a non-zero D3D12 adapter LUID is published or `timeout`
/// elapses.
///
/// Returns immediately via the lock-free fast path when an adapter LUID is already published, even
/// when `timeout` is [`Duration::ZERO`]. Returns `None` if `timeout` expires first.
pub fn wait_adapter_luid(timeout: Duration) -> Option<(i32, u32)> {
    ADAPTER_LUID.wait(timeout)
}

/// Remembers `device`'s adapter for [`adapter_luid`], [`on_adapter_luid`], and
/// [`wait_adapter_luid`]; nothing off D3D12.
pub(crate) fn note_adapter(device: &rune_gpu::Device) {
    let (Some(raw_dev), Some(luid)) = (device.try_raw_d3d12_device(), device.try_adapter_luid()) else {
        return;
    };
    let prev_device = crate::native_surface::lock::lock(&DEVICE).replace(raw_dev.clone());
    drop(prev_device);
    let pending = ADAPTER_LUID.store(luid.HighPart, luid.LowPart);
    // Advance `GENERATION` after updating `DEVICE` and `ADAPTER_LUID` so readers that sample
    // `device_generation()` first treat a concurrent replacement as stale.
    GENERATION.fetch_add(1, Ordering::AcqRel);
    if let Some(pending) = pending {
        ADAPTER_LUID.dispatch(pending);
    }
}

/// After the submission that drew a decoded picture: the decoder may write its texture again.
pub(crate) fn release_decoded(queue: &rune_gpu::Queue, planes: &DecodedPlanes, value: u64) {
    queue.signal_d3d12_fence(&planes.fences.release, value).ok();
}

#[cfg(test)]
#[path = "device_tests.rs"]
mod tests;
