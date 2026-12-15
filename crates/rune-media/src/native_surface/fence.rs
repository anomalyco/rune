//! Cross-platform producer acquire fences for external GPU frames pushed onto [`NativeSurface`].
//!
//! A [`ProducerFence`] represents in-flight GPU work in an external producer (another queue, API,
//! or process) that must complete before Rune samples or copies a frame:
//! - **macOS and iOS:** retained `MTLSharedEvent` pointer + target `u64` value.
//! - **Linux:** owned `sync_file` file descriptor (`std::os::fd::OwnedFd`).
//! - **Windows:** named shared `ID3D11Fence`/`ID3D12Fence` or owned NT shared fence handle +
//!   target `u64` value.
//! - **Other targets (`wasm32`, WASI, …):** uninhabited (`Option<ProducerFence>` is
//!   zero-sized while shared cross-platform signatures compile without `#[cfg]` branches).

#[cfg(any(target_os = "linux", target_os = "android", target_os = "windows"))]
use std::sync::Arc;
#[cfg(all(
    not(target_arch = "wasm32"),
    any(target_os = "macos", target_os = "ios", target_os = "linux", target_os = "android", target_os = "windows", test)
))]
mod waiter;
#[cfg(all(
    not(target_arch = "wasm32"),
    any(target_os = "macos", target_os = "ios", target_os = "linux", target_os = "android", target_os = "windows", test)
))]
pub(crate) use waiter::{DeferredWaiter, PollStatus, WaitStep};
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "linux", target_os = "android", target_os = "windows"))]
pub(crate) use waiter::ImportStep;

/// How Rune synchronizes with a frame's [`ProducerFence`] before sampling or copying it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum FenceWaitMode {
    /// Wait on the GPU queue or command buffer before sampling or copying the frame, falling back
    /// to off-UI-thread readiness waiting (keeping the previous frame on screen) when the active
    /// backend cannot perform a GPU-side wait (for example, Linux Vulkan without
    /// `VK_KHR_external_semaphore_fd`).
    ///
    /// **Caller guarantee:** on a GPU wait, the producer must eventually signal the fence; an
    /// unsignaled fence stalls the queue (D3D12/Vulkan) or fails the command buffer and triggers
    /// device loss (Metal). Use [`Self::DeferUntilSignaled`] when an out-of-process producer may
    /// crash or exit without signaling.
    #[default]
    GpuOrDefer,
    /// Never block a GPU command buffer or queue on the producer fence. Wait off the UI thread
    /// until the fence signals (continuing to draw the previous ready frame in the meantime), then
    /// bump the surface revision and wake the app to import the newly signaled frame.
    DeferUntilSignaled,
}

/// Strategy selected when importing a frame that may carry a [`ProducerFence`].
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "linux", target_os = "android", target_os = "windows", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WaitStrategy {
    /// No fence is attached, or the fence has already reached its target value.
    ReadyNow,
    /// Encode a GPU-side wait on the sampling command buffer or queue.
    GpuWait,
    /// Wait off the UI thread and keep drawing the previous cached frame until ready.
    DeferOffThread,
}

/// Selects how an importer should wait for a frame's producer acquire fence.
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "linux", target_os = "android", target_os = "windows", test))]
pub(crate) const fn resolve_wait_strategy(
    has_fence: bool,
    already_signaled: bool,
    mode: FenceWaitMode,
    backend_supports_gpu_wait: bool,
) -> WaitStrategy {
    if !has_fence || already_signaled {
        return WaitStrategy::ReadyNow;
    }
    match mode {
        FenceWaitMode::GpuOrDefer if backend_supports_gpu_wait => WaitStrategy::GpuWait,
        FenceWaitMode::GpuOrDefer | FenceWaitMode::DeferUntilSignaled => {
            WaitStrategy::DeferOffThread
        }
    }
}

/// Retained macOS `MTLSharedEvent` acquire fence (`signaledValue >= value`).
#[cfg(any(target_os = "macos", target_os = "ios"))]
#[derive(Clone)]
pub(crate) struct MetalFence {
    event: objc2::rc::Retained<objc2::runtime::ProtocolObject<dyn objc2_metal::MTLSharedEvent>>,
    value: u64,
    mode: FenceWaitMode,
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
impl std::fmt::Debug for MetalFence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MetalFence")
            .field("value", &self.value)
            .field("mode", &self.mode)
            .finish()
    }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
impl MetalFence {
    #[allow(unsafe_code)]
    unsafe fn from_raw(shared_event: *mut std::ffi::c_void, value: u64) -> Result<Self, String> {
        use objc2::rc::Retained;
        use objc2::runtime::{NSObjectProtocol, ProtocolObject};
        use objc2_metal::MTLSharedEvent;

        if shared_event.is_null() {
            return Err("null MTLSharedEvent".into());
        }
        // SAFETY: caller guarantees `shared_event` is a live Objective-C object safe to message.
        let ns = unsafe { &*shared_event.cast::<ProtocolObject<dyn NSObjectProtocol>>() };
        if let Some(proto) = <dyn MTLSharedEvent as objc2::ProtocolType>::protocol()
            && !ns.conformsToProtocol(proto)
        {
            return Err("object does not conform to MTLSharedEvent".into());
        }
        // SAFETY: `shared_event` is non-null, live, and conforms to `MTLSharedEvent`;
        // `Retained::retain` adds an owned +1 retain without consuming the caller's retain.
        let event = unsafe { Retained::retain(shared_event.cast::<ProtocolObject<dyn MTLSharedEvent>>()) }
            .ok_or_else(|| "null MTLSharedEvent".to_string())?;
        Ok(Self { event, value, mode: FenceWaitMode::GpuOrDefer })
    }

    pub(crate) fn is_signaled(&self) -> bool {
        use objc2_metal::MTLSharedEvent;
        self.event.signaledValue() >= self.value
    }

    pub(crate) fn strategy(&self) -> WaitStrategy {
        resolve_wait_strategy(true, self.is_signaled(), self.mode, true)
    }

    pub(crate) fn needs_gpu_wait(&self) -> bool {
        self.strategy() == WaitStrategy::GpuWait
    }

    /// Encodes `encodeWaitForEvent:value:` onto Rune's native Metal `CommandEncoder` when this
    /// fence is configured for GPU waits and has not yet signaled. Returns `true` if encoded.
    pub(crate) fn encode_native_wait(&self, encoder: &mut rune_gpu::CommandEncoder) -> bool {
        if !self.needs_gpu_wait() {
            return false;
        }
        #[cfg(feature = "metal-backend")]
        {
            let event = objc2::runtime::ProtocolObject::<dyn objc2_metal::MTLEvent>::from_ref(&*self.event);
            rune_gpu::metal::wait_for_event(encoder, event, self.value)
        }
        #[cfg(not(feature = "metal-backend"))]
        {
            let _ = encoder;
            false
        }
    }

    /// Enables strict relay-event sync lazily on a `wgpu` Metal queue before encoding starts.
    #[allow(unsafe_code)]
    pub(crate) fn ensure_wgpu_strict_sync(queue: &rune_gpu::Queue) -> Result<(), String> {
        #[cfg(feature = "wgpu-metal-fallback")]
        // SAFETY: borrows the underlying wgpu Metal queue only to call the idempotent
        // `enable_strict_event_sync` helper.
        if let Some(hal) = unsafe { queue.as_hal::<rune_gpu::hal::api::Metal>() } {
            hal.enable_strict_event_sync()
                .map_err(|e| format!("enable Metal strict event sync: {e}"))?;
        }
        #[cfg(not(feature = "wgpu-metal-fallback"))]
        let _ = queue;
        Ok(())
    }

    /// Stages `(event, value)` on a `wgpu` Metal queue immediately before `queue.submit`.
    #[allow(unsafe_code)]
    pub(crate) fn stage_wgpu_wait(&self, queue: &rune_gpu::Queue) -> bool {
        if !self.needs_gpu_wait() {
            return false;
        }
        #[cfg(feature = "wgpu-metal-fallback")]
        // SAFETY: borrows the underlying wgpu Metal queue to stage a wait on the next submit.
        if let Some(hal) = unsafe { queue.as_hal::<rune_gpu::hal::api::Metal>() } {
            hal.add_wait_event(self.event.clone(), self.value);
            return true;
        }
        #[cfg(not(feature = "wgpu-metal-fallback"))]
        let _ = queue;
        false
    }

    /// Builds a bounded off-UI-thread polling step for `FenceWaitMode::DeferUntilSignaled`.
    pub(crate) fn make_wait_step(&self) -> WaitStep {
        use objc2_metal::MTLSharedEvent;
        let event = self.event.clone();
        let value = self.value;
        Box::new(move |timeout_ms| {
            if event.signaledValue() >= value
                || (timeout_ms > 0
                    && event.waitUntilSignaledValue_timeoutMS(value, u64::from(timeout_ms)))
            {
                PollStatus::Ready
            } else {
                PollStatus::Pending
            }
        })
    }
}

/// Owned Linux/Android `sync_file` (`dma_fence`) acquire fence descriptor.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[derive(Clone)]
pub(crate) struct SyncFileFence {
    fd: Arc<std::os::fd::OwnedFd>,
    mode: FenceWaitMode,
}

#[cfg(any(target_os = "linux", target_os = "android"))]
impl std::fmt::Debug for SyncFileFence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use std::os::fd::AsRawFd;
        f.debug_struct("SyncFileFence")
            .field("fd", &self.fd.as_raw_fd())
            .field("mode", &self.mode)
            .finish()
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
impl SyncFileFence {
    pub(crate) fn new(fd: std::os::fd::OwnedFd) -> Self {
        Self { fd: Arc::new(fd), mode: FenceWaitMode::GpuOrDefer }
    }

    pub(crate) fn wait_mode(&self) -> FenceWaitMode {
        self.mode
    }

    pub(crate) fn dup_fd(&self) -> Result<std::os::fd::OwnedFd, String> {
        self.fd.try_clone().map_err(|e| format!("dup sync_file fence fd: {e}"))
    }

    pub(crate) fn poll_ready(&self) -> Result<bool, String> {
        use std::os::fd::AsRawFd;
        match poll_sync_fd(self.fd.as_raw_fd(), 0) {
            PollStatus::Ready => Ok(true),
            PollStatus::Pending => Ok(false),
            PollStatus::Failed(msg) => Err(msg),
        }
    }
}

/// Polls a Linux/Android `sync_file` (or pollable readiness) file descriptor for up to `timeout_ms`.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[allow(unsafe_code)]
pub(crate) fn poll_sync_fd(raw_fd: std::os::fd::RawFd, timeout_ms: i32) -> PollStatus {
    if raw_fd < 0 {
        return PollStatus::Failed("invalid sync_file fence descriptor".into());
    }
    let mut pfd = libc::pollfd { fd: raw_fd, events: libc::POLLIN, revents: 0 };
    loop {
        // SAFETY: `pfd` points to one valid stack `pollfd` describing a live descriptor owned by
        // the caller for the duration of `poll`.
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if rc > 0 {
            if pfd.revents & libc::POLLNVAL != 0 {
                return PollStatus::Failed("invalid sync_file fence descriptor".into());
            }
            if pfd.revents & libc::POLLERR != 0 {
                return PollStatus::Failed("producer sync_file fence signaled with error".into());
            }
            if pfd.revents & (libc::POLLIN | libc::POLLHUP) != 0 {
                return PollStatus::Ready;
            }
            return PollStatus::Pending;
        }
        if rc == 0 {
            return PollStatus::Pending;
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return PollStatus::Failed(format!("poll sync_file fence: {err}"));
    }
}

/// Windows D3D11/D3D12 shared acquire fence descriptor (named or owned NT `HANDLE`).
#[cfg(target_os = "windows")]
#[derive(Clone)]
pub(crate) enum WinFenceKind {
    Named(String),
    Handle(Arc<std::os::windows::io::OwnedHandle>),
}

#[cfg(target_os = "windows")]
#[derive(Clone)]
pub(crate) struct WinFence {
    pub(crate) kind: WinFenceKind,
    pub(crate) value: u64,
    pub(crate) mode: FenceWaitMode,
}

#[cfg(target_os = "windows")]
impl std::fmt::Debug for WinFence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s = f.debug_struct("WinFence");
        match &self.kind {
            WinFenceKind::Named(name) => {
                s.field("name", name);
            }
            WinFenceKind::Handle(_) => {
                s.field("handle", &"OwnedHandle(..)");
            }
        }
        s.field("value", &self.value).field("mode", &self.mode).finish()
    }
}

#[cfg(target_os = "windows")]
impl WinFence {
    pub(crate) fn named(name: String, value: u64) -> Self {
        Self { kind: WinFenceKind::Named(name), value, mode: FenceWaitMode::GpuOrDefer }
    }

    pub(crate) fn handle(handle: std::os::windows::io::OwnedHandle, value: u64) -> Result<Self, String> {
        use std::os::windows::io::AsRawHandle;
        let raw = handle.as_raw_handle();
        if raw.is_null() || raw.addr() == (-1_isize) as usize {
            return Err("invalid D3D12 shared fence handle".into());
        }
        Ok(Self::from_arc_handle(Arc::new(handle), value))
    }

    pub(crate) fn from_arc_handle(
        handle: Arc<std::os::windows::io::OwnedHandle>,
        value: u64,
    ) -> Self {
        Self { kind: WinFenceKind::Handle(handle), value, mode: FenceWaitMode::GpuOrDefer }
    }
}

enum FenceInner {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    Metal(MetalFence),
    #[cfg(any(target_os = "linux", target_os = "android"))]
    SyncFile(SyncFileFence),
    #[cfg(target_os = "windows")]
    Win(WinFence),
}

/// Safe RAII producer acquire fence attached to a [`GpuFrame`](super::GpuFrame) or platform frame
/// handle (`macos::PixelBuffer`, `linux::Dmabuf`, `windows::SharedTexture`).
///
/// The producer signals this fence on its GPU queue once the frame's pixels are finished so the
/// producer never has to block a CPU thread before pushing. On targets without external GPU frame
/// import (`ios`, `android`, `wasm32`, …), this type is uninhabited and `Option<ProducerFence>` is
/// zero-sized.
pub struct ProducerFence(FenceInner);

impl std::fmt::Debug for ProducerFence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        #[cfg(not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "linux",
            target_os = "android",
            target_os = "windows"
        )))]
        {
            let _ = f;
            match self.0 {}
        }
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "linux",
            target_os = "android",
            target_os = "windows"
        ))]
        match &self.0 {
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            FenceInner::Metal(m) => f.debug_tuple("ProducerFence").field(m).finish(),
            #[cfg(any(target_os = "linux", target_os = "android"))]
            FenceInner::SyncFile(s) => f.debug_tuple("ProducerFence").field(s).finish(),
            #[cfg(target_os = "windows")]
            FenceInner::Win(w) => f.debug_tuple("ProducerFence").field(w).finish(),
        }
    }
}

impl ProducerFence {
    /// Retains a borrowed macOS `id<MTLSharedEvent>` (does not consume the caller's retain) that
    /// the producer will signal to at least `value` once the frame's GPU writes are complete.
    ///
    /// Returns `Err` when `shared_event` is null or does not conform to `MTLSharedEvent`.
    ///
    /// # Safety
    /// `shared_event` must be either null or a live Objective-C object pointer safe to message
    /// (`conformsToProtocol:` / `retain`). With [`FenceWaitMode::GpuOrDefer`] (default), the
    /// producer must eventually signal `shared_event` to at least `value` so Metal does not fail
    /// the waiting command buffer and trigger device loss.
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    #[allow(unsafe_code)]
    pub unsafe fn from_metal_shared_event(
        shared_event: *mut std::ffi::c_void,
        value: u64,
    ) -> Result<Self, String> {
        // SAFETY: caller upholds `MetalFence::from_raw`'s pointer liveness preconditions.
        unsafe { MetalFence::from_raw(shared_event, value) }.map(|m| Self(FenceInner::Metal(m)))
    }

    /// Takes ownership of a Linux/Android `sync_file` (`dma_fence`) file descriptor signaled when
    /// the producer's GPU writes to the dmabuf or `AHardwareBuffer` are complete (for example from
    /// `vkGetSemaphoreFdKHR` / `vkGetFenceFdKHR` `SYNC_FD`, `eglDupNativeFenceFDANDROID`, or
    /// `AImageReader_acquireLatestImageAsync`).
    ///
    /// Android and Linux APIs return `-1` when a fence is already signaled; callers should pass
    /// `None` (no acquire fence) for `-1` rather than wrapping it in an `OwnedFd`.
    ///
    /// Closed automatically on `Drop`.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub fn from_sync_file(fd: std::os::fd::OwnedFd) -> Self {
        Self(FenceInner::SyncFile(SyncFileFence::new(fd)))
    }

    /// References a Windows named shared `ID3D11Fence` / `ID3D12Fence` (`OpenSharedHandleByName`)
    /// that the producer will signal to at least `value` once the shared texture is written.
    ///
    /// Returns `Err` when `name` is empty.
    #[cfg(target_os = "windows")]
    pub fn from_d3d12_named_fence(name: impl Into<String>, value: u64) -> Result<Self, String> {
        let name = name.into();
        if name.is_empty() {
            return Err("D3D12 shared fence name must not be empty".into());
        }
        Ok(Self(FenceInner::Win(WinFence::named(name, value))))
    }

    /// Takes ownership of a Windows NT shared fence handle (`ID3D11Fence` / `ID3D12Fence` created
    /// with `CreateSharedHandle` or duplicated via `DuplicateHandle`) signaled to at least `value`
    /// once the shared texture is written.
    ///
    /// Closed automatically on `Drop`. Returns `Err` for null or `INVALID_HANDLE_VALUE`.
    #[cfg(target_os = "windows")]
    pub fn from_d3d12_handle(
        handle: std::os::windows::io::OwnedHandle,
        value: u64,
    ) -> Result<Self, String> {
        WinFence::handle(handle, value).map(|w| Self(FenceInner::Win(w)))
    }

    /// Takes ownership of a raw Windows NT shared fence `HANDLE` signaled to at least `value`
    /// once the shared texture is written. Closed via `CloseHandle` on `Drop`.
    ///
    /// Returns `Err` when `handle` is null or `INVALID_HANDLE_VALUE`.
    ///
    /// # Safety
    /// When non-null and not `INVALID_HANDLE_VALUE`, `handle` must be a uniquely owned live Win32
    /// kernel handle compatible with `CloseHandle` (such as from `CreateSharedHandle` or
    /// `DuplicateHandle`). The caller must not close `handle` after this call returns `Ok`.
    #[cfg(target_os = "windows")]
    #[allow(unsafe_code)]
    pub unsafe fn from_d3d12_raw_handle(
        handle: *mut std::ffi::c_void,
        value: u64,
    ) -> Result<Self, String> {
        use std::os::windows::io::FromRawHandle;
        if handle.is_null() || handle.addr() == (-1_isize) as usize {
            return Err("invalid D3D12 shared fence handle".into());
        }
        // SAFETY: caller transfers unique ownership of a valid non-null, non-invalid Win32 handle.
        let owned = unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(handle) };
        Self::from_d3d12_handle(owned, value)
    }

    /// Configures whether Rune waits on the GPU ([`FenceWaitMode::GpuOrDefer`], default) or waits
    /// off the UI thread while continuing to draw the previous ready frame
    /// ([`FenceWaitMode::DeferUntilSignaled`]).
    pub fn with_wait_mode(self, mode: FenceWaitMode) -> Self {
        #[cfg(not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "linux",
            target_os = "android",
            target_os = "windows"
        )))]
        {
            let _ = mode;
            match self.0 {}
        }
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "linux",
            target_os = "android",
            target_os = "windows"
        ))]
        {
            let mut this = self;
            match &mut this.0 {
                #[cfg(any(target_os = "macos", target_os = "ios"))]
                FenceInner::Metal(m) => m.mode = mode,
                #[cfg(any(target_os = "linux", target_os = "android"))]
                FenceInner::SyncFile(s) => s.mode = mode,
                #[cfg(target_os = "windows")]
                FenceInner::Win(w) => w.mode = mode,
            }
            this
        }
    }

    /// Configured [`FenceWaitMode`] for this fence.
    pub const fn wait_mode(&self) -> FenceWaitMode {
        #[cfg(not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "linux",
            target_os = "android",
            target_os = "windows"
        )))]
        match self.0 {}
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "linux",
            target_os = "android",
            target_os = "windows"
        ))]
        match &self.0 {
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            FenceInner::Metal(m) => m.mode,
            #[cfg(any(target_os = "linux", target_os = "android"))]
            FenceInner::SyncFile(s) => s.mode,
            #[cfg(target_os = "windows")]
            FenceInner::Win(w) => w.mode,
        }
    }

    /// Target timeline value for timeline fences (`Some(value)` on macOS `MTLSharedEvent` and
    /// Windows D3D12 shared fences; `None` for binary Linux/Android `sync_file` descriptors).
    pub const fn value(&self) -> Option<u64> {
        #[cfg(not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "linux",
            target_os = "android",
            target_os = "windows"
        )))]
        match self.0 {}
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "linux",
            target_os = "android",
            target_os = "windows"
        ))]
        match &self.0 {
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            FenceInner::Metal(m) => Some(m.value),
            #[cfg(any(target_os = "linux", target_os = "android"))]
            FenceInner::SyncFile(_) => None,
            #[cfg(target_os = "windows")]
            FenceInner::Win(w) => Some(w.value),
        }
    }

    /// Non-blocking readiness check when queryable without a GPU device (`Some(bool)` on macOS,
    /// Linux, and Android; `None` on Windows, where querying an `ID3D12Fence` requires opening it
    /// on D3D12, or on Linux/Android if polling the descriptor returns an error).
    pub fn try_is_signaled(&self) -> Option<bool> {
        #[cfg(not(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "linux",
            target_os = "android",
            target_os = "windows"
        )))]
        match self.0 {}
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "linux",
            target_os = "android",
            target_os = "windows"
        ))]
        match &self.0 {
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            FenceInner::Metal(m) => Some(m.is_signaled()),
            #[cfg(any(target_os = "linux", target_os = "android"))]
            FenceInner::SyncFile(s) => s.poll_ready().ok(),
            #[cfg(target_os = "windows")]
            FenceInner::Win(_) => None,
        }
    }

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    pub(crate) fn into_metal(self) -> MetalFence {
        match self.0 {
            FenceInner::Metal(m) => m,
        }
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub(crate) fn into_sync_file(self) -> SyncFileFence {
        match self.0 {
            FenceInner::SyncFile(s) => s,
        }
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn into_win(self) -> WinFence {
        match self.0 {
            FenceInner::Win(w) => w,
        }
    }
}

