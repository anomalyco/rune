//! What a page logs of its GPU device's uncaptured errors. A frame that fails validation fails
//! the same way every frame after it, and a browser stops logging a device's errors after a few
//! hundred, so the cause scrolls away under copies of it. Rune logs the first error with the
//! adapter it happened on, each different error once after it, and stops after a few.

/// How many different errors are logged before the rest are muted.
const DIFFERENT: usize = 4;

/// What to do with an uncaptured error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Note {
    /// The device's first error: log it with the adapter's description.
    First,
    /// An error not seen before: log it.
    New,
    /// The error that reached the limit: say that the rest won't be logged.
    Mute,
    /// Seen before, or past the limit: log nothing.
    Quiet,
}

/// The errors a device has reported.
#[derive(Default)]
pub struct ErrorLog {
    /// Frozen messages: `Box<str>` is exact-size and 8 bytes smaller than `String` per entry.
    seen: Vec<Box<str>>,
}

impl ErrorLog {
    pub fn note(&mut self, message: &str) -> Note {
        if self.seen.len() > DIFFERENT || self.seen.iter().any(|m| &**m == message) {
            return Note::Quiet;
        }
        self.seen.push(message.into());
        match self.seen.len() {
            1 => Note::First,
            n if n > DIFFERENT => Note::Mute,
            _ => Note::New,
        }
    }
}

/// Whether `device`'s GPU was removed (a reset after a timeout, a driver update, a GPU
/// unplugged). D3D12 says so before wgpu does: Rune's wgpu-hal keeps a removed device's work
/// pending, never finished (`vendor/wgpu-hal`, `Device::reached`), and wgpu hears of the
/// removal only at the device's next submission. False on other backends, whose loss reaches
/// wgpu's lost callback.
#[allow(unsafe_code)]
pub fn removed(device: &crate::Device) -> bool {
    #[cfg(target_os = "windows")]
    {
        // SAFETY: the device's D3D12 interface, asked whether it was removed.
        unsafe { device.as_hal::<wgpu::hal::api::Dx12>() }
            .is_some_and(|d| unsafe { d.raw_device().GetDeviceRemovedReason() }.is_err())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = device;
        false
    }
}

/// Why `poll` gave no status.
#[derive(Debug)]
pub enum PollFailed {
    /// The device is gone: nothing it was given will finish.
    Lost,
    /// The wait timed out, or named a submission the queue never had.
    Wait(crate::PollError),
}

impl std::fmt::Display for PollFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PollFailed::Lost => f.write_str("the GPU device was lost"),
            PollFailed::Wait(error) => std::fmt::Display::fmt(error, f),
        }
    }
}

/// `Device::poll`, every Rune wait on the GPU goes through: a lost or removed device is an
/// error, never a wait that can't end and never a panic. wgpu 30 panics in `poll` once a fence
/// read fails ("Error in Device::poll: Parent device is lost"): on Vulkan that is how a lost
/// device shows. Until wgpu returns that as an error, the panic is caught here, and only that
/// one (wgpu holds no lock when it panics there; a callback's panic during the poll goes on).
/// On D3D12 the removal is asked first, so it never reaches wgpu's panic.
pub fn poll(device: &crate::Device, kind: crate::PollType) -> Result<crate::PollStatus, PollFailed> {
    if removed(device) {
        return Err(PollFailed::Lost);
    }
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| device.poll(kind))) {
        Ok(Ok(status)) => Ok(status),
        Ok(Err(_)) if removed(device) => Err(PollFailed::Lost),
        Ok(Err(error)) => Err(PollFailed::Wait(error)),
        Err(panic) => lost_or_resume(panic),
    }
}

/// A panic caught in `Device::poll`: wgpu's lost-device panic is [`PollFailed::Lost`], any other
/// goes on unwinding. Out of line, as a healthy poll never panics.
#[cold]
#[inline(never)]
fn lost_or_resume(panic: Box<dyn std::any::Any + Send>) -> Result<crate::PollStatus, PollFailed> {
    let message = panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap_or("");
    if message.starts_with("Error in Device::poll") {
        return Err(PollFailed::Lost);
    }
    std::panic::resume_unwind(panic)
}

/// `removed` for one device, cheap enough to ask every frame: `removed` costs about 200 ns a
/// call on D3D12 (`GetDeviceRemovedReason` is most of it), while this reads a fence of its own,
/// never signalled, which D3D12 sets to `u64::MAX` when it removes the device.
pub struct Removal {
    #[cfg(target_os = "windows")]
    fence: Option<RemovalFence>,
}

/// D3D12 fences are free-threaded.
#[cfg(target_os = "windows")]
struct RemovalFence(windows::Win32::Graphics::Direct3D12::ID3D12Fence);
#[cfg(target_os = "windows")]
// SAFETY: ID3D12Fence is free-threaded; it is only read.
#[allow(unsafe_code)]
unsafe impl Send for RemovalFence {}
#[cfg(target_os = "windows")]
// SAFETY: as for Send.
#[allow(unsafe_code)]
unsafe impl Sync for RemovalFence {}

impl Removal {
    /// Watches `device`; on other backends, and if the fence can't be made, it never reads removed.
    #[allow(unsafe_code)]
    pub fn watch(device: &crate::Device) -> Removal {
        #[cfg(target_os = "windows")]
        {
            // SAFETY: a fence made on the device's D3D12 interface, only ever read.
            let fence = unsafe { device.as_hal::<wgpu::hal::api::Dx12>() }
                .and_then(|d| unsafe { d.raw_device().CreateFence(0, windows::Win32::Graphics::Direct3D12::D3D12_FENCE_FLAG_NONE) }.ok())
                .map(RemovalFence);
            Removal { fence }
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = device;
            Removal {}
        }
    }

    #[allow(unsafe_code)]
    pub fn removed(&self) -> bool {
        #[cfg(target_os = "windows")]
        {
            // SAFETY: a plain read of a live fence.
            self.fence.as_ref().is_some_and(|f| unsafe { f.0.GetCompletedValue() } == u64::MAX)
        }
        #[cfg(not(target_os = "windows"))]
        false
    }
}

/// Whether `instance`'s underlying DXGI factory still matches the current adapter and display
/// topology (`IDXGIFactory1::IsCurrent`). Returns `false` after a Windows GPU driver reinstall
/// or adapter topology change so callers build a fresh `wgpu::Instance` instead of pairing a
/// newly created device with a stale factory. Always `true` on non-DX12 backends.
#[allow(unsafe_code)]
pub fn instance_is_current(instance: &crate::Instance) -> bool {
    #[cfg(target_os = "windows")]
    {
        // SAFETY: borrows wgpu's DX12 HAL instance only to query `IDXGIFactory1::IsCurrent`,
        // which takes no caller pointers and reads DXGI's topology generation counter.
        unsafe { instance.as_hal::<wgpu::hal::api::Dx12>() }
            .is_none_or(|hal| unsafe { hal.raw_factory4().IsCurrent() }.as_bool())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = instance;
        true
    }
}

/// Looks up a cached instance matching `key` (and requiring `!is_direct` when
/// `require_non_direct` is set). Reuses it when `is_current` holds, replaces the stale entry in
/// place when `is_current` returns `false`, or inserts a new entry on a miss.
pub fn cached_instance<K: PartialEq, I: Clone>(
    cache: &mut Vec<(K, bool, I)>,
    key: K,
    require_non_direct: bool,
    is_current: impl Fn(&I) -> bool,
    create: impl FnOnce() -> (I, bool),
) -> I {
    if let Some(index) = cache
        .iter()
        .position(|(k, is_direct, _)| *k == key && (!require_non_direct || !*is_direct))
    {
        if is_current(&cache[index].2) {
            return cache[index].2.clone();
        }
        let (fresh, is_direct) = create();
        cache[index] = (key, is_direct, fresh.clone());
        return fresh;
    }
    let (fresh, is_direct) = create();
    cache.push((key, is_direct, fresh.clone()));
    fresh
}

/// Looks up a cached instance in `cache` matching `key` (and requiring `!is_direct` when
/// `require_non_direct` is set), releasing the mutex across `create` and across dropping any
/// replaced or redundant instance.
///
/// Releasing the cache mutex before calling `create` guarantees that callbacks triggered during
/// instance construction (such as `wgpu-hal` `log::*` hooks during `wgpu::Instance::new`) never
/// execute while the cache lock is held, preventing self-deadlock on re-entrant cache access.
///
/// Strictly inside the insertion mutex, `current_gen()` is compared against `expected_gen` before
/// storing the newly created instance. If teardown advanced the generation while `create` ran
/// (for example a Linux display-handle change and eviction), the fresh instance is returned
/// cleanly without caching a stale entry. If another thread or re-entrant call already installed a
/// current entry while the lock was released, the already-cached entry is returned and the
/// redundant fresh instance is dropped outside the lock so all callers still share one instance.
pub fn cached_instance_unlocked<K: PartialEq, I: Clone>(
    cache: &std::sync::Mutex<Vec<(K, bool, I)>>,
    key: K,
    require_non_direct: bool,
    is_current: impl Fn(&I) -> bool,
    expected_gen: u64,
    current_gen: impl Fn() -> u64,
    create: impl FnOnce() -> (I, bool),
) -> I {
    {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, _, inst)) = guard
            .iter()
            .find(|(k, is_direct, _)| *k == key && (!require_non_direct || !*is_direct))
            && is_current(inst)
        {
            return inst.clone();
        }
    }

    let (fresh, is_direct) = create();

    let (chosen, retired) = {
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if current_gen() != expected_gen {
            (fresh, None)
        } else if let Some(index) = guard
            .iter()
            .position(|(k, entry_direct, _)| *k == key && (!require_non_direct || !*entry_direct))
        {
            if is_current(&guard[index].2) {
                (guard[index].2.clone(), Some(fresh))
            } else {
                let prev = std::mem::replace(&mut guard[index], (key, is_direct, fresh.clone()));
                (fresh, Some(prev.2))
            }
        } else {
            guard.push((key, is_direct, fresh.clone()));
            (fresh, None)
        }
    };
    drop(retired);
    chosen
}

/// Errors captured by pushing `Validation`, `OutOfMemory`, and `Internal` error scopes around
/// a synchronous `wgpu` operation and popping all three in reverse (LIFO) order.
#[derive(Debug)]
pub struct ScopeErrors<E = crate::Error> {
    pub memory: Option<E>,
    pub internal: Option<E>,
    pub validation: Option<E>,
}

/// Runs `op` inside `Validation`, `OutOfMemory`, and `Internal` error scopes on `device`,
/// unconditionally popping all three in strict reverse (LIFO) order on both native and `wasm32`
/// (`wgpu-core` / WebGL2).
///
/// Only the future resolver differs between targets (`rune_core::task::block_on` on native, immediate
/// poll on `wasm32`); push and pop order are shared in one function so native tests cover the
/// exact order executed on WebGL2.
pub fn with_error_scopes<T>(device: &crate::Device, op: impl FnOnce() -> T) -> (T, ScopeErrors) {
    with_error_scopes_using(
        |filter| device.push_error_scope(filter),
        op,
        |guard| resolve_scope(guard.pop()),
    )
}

/// Generic core of [`with_error_scopes`]: pushes `Validation`, `OutOfMemory`, then `Internal`,
/// runs `op`, and unconditionally pops `Internal`, `OutOfMemory`, then `Validation` in reverse
/// order before returning.
pub(crate) fn with_error_scopes_using<G, E, T>(
    mut push: impl FnMut(crate::ErrorFilter) -> G,
    op: impl FnOnce() -> T,
    mut pop: impl FnMut(G) -> Option<E>,
) -> (T, ScopeErrors<E>) {
    let validation = push(crate::ErrorFilter::Validation);
    let memory = push(crate::ErrorFilter::OutOfMemory);
    let internal = push(crate::ErrorFilter::Internal);
    let out = op();
    // Pop strictly in reverse push order into locals so argument evaluation order or
    // short-circuiting combinators can never pop out of order or leave a scope open.
    let internal = pop(internal);
    let memory = pop(memory);
    let validation = pop(validation);
    (out, ScopeErrors { memory, internal, validation })
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_scope<F: std::future::Future<Output = Option<crate::Error>>>(fut: F) -> Option<crate::Error> {
    rune_core::task::block_on(fut)
}

#[cfg(target_arch = "wasm32")]
fn resolve_scope<F: std::future::Future<Output = Option<crate::Error>>>(fut: F) -> Option<crate::Error> {
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    match std::pin::pin!(fut).poll(&mut cx) {
        std::task::Poll::Ready(err) => err,
        std::task::Poll::Pending => None,
    }
}

#[cfg(test)]
#[path = "health_tests.rs"]
mod tests;
