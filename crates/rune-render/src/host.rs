//! Process-unique device identity (`DeviceKey`) and cold host-service hooks.
//!
//! Keeps `rune-render` strictly below `rune` (zero `winit`, `Runtime`, or `Gpu` dependencies)
//! while preserving browser WebGPU async error scopes, Linux/glibc post-compile heap trim,
//! background worker thread-CPU timing, and weak-lease DX12 shader-cache trimming.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// Process-unique key identifying the GPU device a frame draws on: a new device never reuses an
/// earlier key, unlike backend-recycled `wgpu::Device` handles.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DeviceKey(u64);

impl DeviceKey {
    #[doc(hidden)]
    #[inline]
    pub fn next() -> DeviceKey {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        DeviceKey(NEXT.fetch_add(1, Ordering::Relaxed))
    }

    #[inline]
    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

/// Optional weak host attachment installed once on an attached renderer (`Renderer::attach_gpu`).
///
/// Implementations must hold only weak leases and shared atomic loss/latch flags — never a strong
/// `wgpu::Device` — so dropping a lost D3D12 device never pins it across recovery.
pub trait HostDeviceHooks: Send + Sync {
    /// Lock-free device-lost predicate (`GpuCallbacks::is_lost`).
    fn is_lost(&self) -> bool;

    /// Monotonic count of uncaptured GPU device errors (`GpuCallbacks::error_gen`).
    fn error_gen(&self) -> u64;

    /// Returns `true` once the owning device is lost or any attached terminal latch has tripped.
    #[cfg(not(target_arch = "wasm32"))]
    fn is_lost_or_terminal_failed(&self) -> bool;

    /// Upgrades the weak device lease briefly to shrink oversized GPU buffers or trim backend
    /// caches when the device is still live and unremoved.
    #[cfg(not(target_arch = "wasm32"))]
    fn with_live_device_for_trim(&self, f: &mut dyn FnMut(&rune_gpu::Device));
}

#[cfg(not(target_arch = "wasm32"))]
pub struct NativeHostServices {
    pub post_compile_trim: fn(),
    pub thread_cpu: fn() -> Option<u64>,
    pub cpu_ns: fn(u64) -> Option<f64>,
    #[cfg(target_os = "windows")]
    pub calibrate_cpu_clock: fn(),
}

#[cfg(not(target_arch = "wasm32"))]
static NATIVE_SERVICES: OnceLock<NativeHostServices> = OnceLock::new();

#[cfg(not(target_arch = "wasm32"))]
pub fn register_native_host_services(services: NativeHostServices) {
    NATIVE_SERVICES.set(services).ok();
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn maybe_trim_heap_post_compile() {
    if let Some(s) = NATIVE_SERVICES.get() {
        (s.post_compile_trim)();
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
#[doc(hidden)]
pub fn thread_cpu() -> Option<u64> {
    NATIVE_SERVICES.get().and_then(|s| (s.thread_cpu)())
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
#[doc(hidden)]
pub fn cpu_ns(raw: u64) -> Option<f64> {
    NATIVE_SERVICES.get().and_then(|s| (s.cpu_ns)(raw))
}

#[cfg(target_os = "windows")]
#[inline]
#[doc(hidden)]
pub fn calibrate_cpu_clock() {
    if let Some(s) = NATIVE_SERVICES.get() {
        (s.calibrate_cpu_clock)();
    }
}

/// Captured browser WebGPU JS error scopes (`validation`, `out-of-memory`, `internal`) pushed
/// around a cold shader/pipeline build on `wasm32`.
#[cfg(target_arch = "wasm32")]
pub struct WebScopes {
    pop: Box<dyn FnOnce(Box<dyn FnOnce(Option<String>)>)>,
}

#[cfg(target_arch = "wasm32")]
impl WebScopes {
    pub fn new(pop: impl FnOnce(Box<dyn FnOnce(Option<String>)>) + 'static) -> Self {
        Self { pop: Box::new(pop) }
    }

    pub fn pop(self, answer: impl FnOnce(Option<String>) + 'static) {
        (self.pop)(Box::new(answer));
    }
}

#[cfg(target_arch = "wasm32")]
pub struct WebHostServices {
    pub push_scopes: fn(&rune_gpu::Device) -> Option<WebScopes>,
    pub device_summary: fn(&rune_gpu::Device) -> String,
}

#[cfg(target_arch = "wasm32")]
static WEB_SERVICES: OnceLock<WebHostServices> = OnceLock::new();

#[cfg(target_arch = "wasm32")]
pub fn register_web_host_services(services: WebHostServices) {
    WEB_SERVICES.set(services).ok();
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn push_web_scopes(device: &rune_gpu::Device) -> Option<WebScopes> {
    WEB_SERVICES.get().and_then(|s| (s.push_scopes)(device))
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn web_device_summary(device: &rune_gpu::Device) -> String {
    WEB_SERVICES
        .get()
        .map_or_else(|| "WebGPU".to_owned(), |s| (s.device_summary)(device))
}
