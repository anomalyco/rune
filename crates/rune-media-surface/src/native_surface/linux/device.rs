//! Process-wide Linux Vulkan render-device registry (`device_uuid`, `on_device_uuid`,
//! `import_target`, `import_formats`, and `render_gpu_info`).

use std::sync::{Arc, Mutex};

/// Where a producer renders frames Rune can import.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ImportTarget {
    /// The render node of the GPU Rune draws windows on (`/dev/dri/renderD128`), when its driver
    /// says (`VK_EXT_physical_device_drm`).
    pub render_node: Option<String>,
}

/// PCI vendor ID and optional DRM render node of the Vulkan physical device Rune draws windows on.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderGpuInfo {
    pub vendor_id: u32,
    pub render_node: Option<String>,
}

type DeviceUuidListener = Arc<dyn Fn([u8; 16]) + Send + Sync>;

struct DeviceUuidInner {
    current: Option<[u8; 16]>,
    listeners: Vec<DeviceUuidListener>,
}

impl DeviceUuidInner {
    const fn new() -> Self {
        Self {
            current: None,
            listeners: Vec::new(),
        }
    }
}

/// Listener snapshot cloned under `DeviceUuidSlot::inner` to invoke after releasing internal and
/// caller locks (such as `GPU_INIT`).
#[must_use = "dispatch pending device UUID notifications after releasing caller locks"]
pub(crate) struct PendingDeviceUuidNotify {
    uuid: [u8; 16],
    listeners: Vec<DeviceUuidListener>,
}

impl PendingDeviceUuidNotify {
    pub(crate) fn dispatch(self) {
        for listener in self.listeners {
            invoke_listener(&listener, self.uuid);
        }
    }
}

/// Stores the active window device's Vulkan `deviceUUID` alongside registered change listeners.
/// [`Self::get`], [`Self::commit`], and [`Self::subscribe`] serialize through `inner` so paired
/// device metadata updates (`RENDER_GPU`, `TARGET`, `FORMATS`) are visible before any subscriber
/// observes a new UUID, while callbacks and retired allocations always run outside `inner`.
struct DeviceUuidSlot {
    inner: Mutex<DeviceUuidInner>,
}

impl DeviceUuidSlot {
    const fn new() -> Self {
        Self {
            inner: Mutex::new(DeviceUuidInner::new()),
        }
    }

    fn get(&self) -> Option<[u8; 16]> {
        crate::native_surface::lock::lock(&self.inner).current
    }

    /// Runs `on_lock`, stores the normalized UUID (`None` for unknown or all-zero), and clones the
    /// listener snapshot when transitioning to a distinct non-zero UUID. Returns the retired value
    /// from `on_lock` and any listener snapshot after dropping `inner` so neither is dropped or
    /// invoked while `inner` is held.
    fn commit<T>(
        &self,
        uuid: Option<[u8; 16]>,
        on_lock: impl FnOnce() -> T,
    ) -> (T, Option<PendingDeviceUuidNotify>) {
        let uuid = normalize_uuid(uuid);
        let mut inner = crate::native_surface::lock::lock(&self.inner);
        let retired = on_lock();
        let prev = inner.current;
        inner.current = uuid;
        let pending = match uuid {
            Some(next) if prev != Some(next) && !inner.listeners.is_empty() => {
                Some(PendingDeviceUuidNotify {
                    uuid: next,
                    listeners: inner.listeners.clone(),
                })
            }
            _ => None,
        };
        drop(inner);
        (retired, pending)
    }

    fn subscribe(&self, listener: DeviceUuidListener) {
        let current = {
            let mut inner = crate::native_surface::lock::lock(&self.inner);
            inner.listeners.push(Arc::clone(&listener));
            inner.current
        };
        if let Some(uuid) = current {
            invoke_listener(&listener, uuid);
        }
    }
}

fn normalize_uuid(uuid: Option<[u8; 16]>) -> Option<[u8; 16]> {
    uuid.filter(|bytes| *bytes != [0; 16])
}

fn invoke_listener(listener: &DeviceUuidListener, uuid: [u8; 16]) {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| listener(uuid))).ok();
}

static RENDER_GPU: Mutex<Option<RenderGpuInfo>> = Mutex::new(None);
static DEVICE_UUID: DeviceUuidSlot = DeviceUuidSlot::new();
static TARGET: Mutex<Option<ImportTarget>> = Mutex::new(None);
static FORMATS: Mutex<Vec<(u32, u64)>> = Mutex::new(Vec::new());

/// The Vulkan render GPU recorded by the last window Rune created, when available.
#[doc(hidden)]
pub fn render_gpu_info() -> Option<RenderGpuInfo> {
    crate::native_surface::lock::lock(&RENDER_GPU).clone()
}

/// The Vulkan `deviceUUID` (`VkPhysicalDeviceIDProperties.deviceUUID`) of the GPU the last window
/// Rune made draws on, once it has made one with Vulkan 1.1+: a producer of dmabufs creates its
/// Vulkan device on it so Rune can import frames without a cross-GPU copy. `None` before a window
/// is made, or off Vulkan 1.1+.
pub fn device_uuid() -> Option<[u8; 16]> {
    DEVICE_UUID.get()
}

/// Registers `f` to run whenever Rune publishes a transition to a different non-zero Vulkan
/// `deviceUUID` for a window's device.
///
/// If a non-zero UUID is already known when registering, `f` runs once immediately on the calling
/// thread with that UUID. Transitions clone the listener snapshot under the internal mutex and
/// invoke `f` once afterward, strictly outside both internal locks and `GPU_INIT`, so `f` may
/// safely call [`device_uuid`], [`on_device_uuid`], [`import_target`], [`import_formats`], or query
/// adapters without deadlocking. Panics are caught with `std::panic::catch_unwind` (when built with
/// unwinding; `panic = "abort"` still aborts) so later listeners still run.
///
/// Because callbacks execute outside locks, a transition notification on another thread may run
/// concurrently or out of order with a late subscriber's initial delivery (or another transition);
/// callers wanting the latest value should read [`device_uuid`]. Repeated notes with the same UUID
/// are ignored. When a window device has no known non-zero UUID (off Vulkan 1.1+ or all zeroes),
/// [`device_uuid`] clears to `None` without calling `f`; a later transition back to a non-zero UUID
/// notifies `f`. Listeners remain registered for the lifetime of the process.
pub fn on_device_uuid(f: impl Fn([u8; 16]) + Send + Sync + 'static) {
    DEVICE_UUID.subscribe(Arc::new(f));
}

/// The GPU the last window Rune made draws on, once one has been made with a Vulkan device that
/// imports dmabufs (`VK_EXT_external_memory_dma_buf` and `VK_EXT_image_drm_format_modifier`);
/// `None` before, or when it can't.
pub fn import_target() -> Option<ImportTarget> {
    crate::native_surface::lock::lock(&TARGET).clone()
}

/// Explicit `(fourcc, modifier)` pairs the last window's Vulkan device can import via
/// `VK_EXT_image_drm_format_modifier`. Empty before a window device is noted or when dmabuf import
/// is unavailable; never contains [`DRM_FORMAT_MOD_INVALID`](super::DRM_FORMAT_MOD_INVALID).
pub fn import_formats() -> Vec<(u32, u64)> {
    crate::native_surface::lock::lock(&FORMATS).clone()
}

/// Queries explicit `(fourcc, modifier)` pairs `device` can import via
/// `VK_EXT_image_drm_format_modifier`. Never contains
/// [`DRM_FORMAT_MOD_INVALID`](super::DRM_FORMAT_MOD_INVALID).
pub fn import_formats_for_device(device: &rune_gpu::Device) -> Vec<(u32, u64)> {
    super::vulkan::query_device_modifiers(device).pairs(device.features())
}

/// Remembers `device`'s GPU, Vulkan UUID, and importable DRM `(fourcc, modifier)` pairs for
/// [`device_uuid`], [`on_device_uuid`], [`import_target`], [`import_formats`], and
/// [`render_gpu_info`].
///
/// Serializes `RENDER_GPU`, `TARGET`, `FORMATS`, `DEVICE_UUID`, and listener snapshot cloning under
/// `DeviceUuidSlot::inner` (lock order: `GPU_INIT` -> `DeviceUuidSlot::inner` ->
/// `RENDER_GPU`/`TARGET`/`FORMATS`), dropping retired values outside all mutexes. Callers holding
/// `GPU_INIT` must dispatch the returned [`PendingDeviceUuidNotify`] only after dropping
/// `GPU_INIT`.
pub(crate) fn note_device(device: &rune_gpu::Device) -> Option<PendingDeviceUuidNotify> {
    let gpu = super::vulkan::render_gpu_info(device);
    let uuid = super::vulkan::device_uuid(device);
    let supported = device
        .features()
        .contains(rune_gpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF);
    let target = supported.then(|| ImportTarget {
        render_node: gpu.as_ref().and_then(|info| info.render_node.clone()),
    });
    let formats = if supported {
        import_formats_for_device(device)
    } else {
        Vec::new()
    };
    let (retired, pending) = DEVICE_UUID.commit(uuid, || {
        let old_gpu = std::mem::replace(&mut *crate::native_surface::lock::lock(&RENDER_GPU), gpu);
        let old_target = std::mem::replace(&mut *crate::native_surface::lock::lock(&TARGET), target);
        let old_formats =
            std::mem::replace(&mut *crate::native_surface::lock::lock(&FORMATS), formats);
        (old_gpu, old_target, old_formats)
    });
    drop(retired);
    pending
}

#[cfg(test)]
#[path = "device_tests.rs"]
mod tests;
