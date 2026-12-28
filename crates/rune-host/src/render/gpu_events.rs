//! `on_gpu`: when Rune makes a GPU device for a window or overlay, and when a frame first
//! presents on it, for an app that guards its launches against a GPU driver that crashes.

use std::sync::OnceLock;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicBool, Ordering};

/// What `on_gpu`'s hook hears.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuEvent {
    /// Rune is about to make a GPU device: for the first window or overlay that draws, or for
    /// one that draws after the last device went with its surfaces.
    Starting,
    /// The first frame since the last `Starting` drew: a window's or overlay's present, or the
    /// pass `warm_gpu` runs on the device it makes.
    Drew,
}

#[doc(hidden)] pub type Hook = Box<dyn Fn(GpuEvent) + Send + Sync>;

#[doc(hidden)] pub struct ReadyInstant(OnceLock<crate::time::Instant>);

impl ReadyInstant {
    const fn new() -> Self {
        Self(OnceLock::new())
    }

    fn get(&self) -> Option<crate::time::Instant> {
        self.0.get().copied()
    }

    fn record_if(
        &self,
        draws_surfaces: bool,
        backend: rune_gpu::Backend,
        now: impl FnOnce() -> crate::time::Instant,
    ) -> bool {
        if !draws_surfaces || backend == rune_gpu::Backend::Noop {
            return false;
        }
        let mut recorded = false;
        self.0.get_or_init(|| {
            recorded = true;
            now()
        });
        recorded
    }
}

static HOOK: OnceLock<Hook> = OnceLock::new();
static READY_INSTANT: ReadyInstant = ReadyInstant::new();
/// A device was made and nothing has presented on it yet.
#[cfg(not(target_arch = "wasm32"))]
static WAITING: AtomicBool = AtomicBool::new(false);

/// Calls `f` on the thread that makes a GPU device (`GpuEvent::Starting`) and on the thread that
/// presents its first frame (`GpuEvent::Drew`). A tray app whose windows and overlays wait
/// hidden makes no device until one shows, so a launch that never draws hears nothing. Set it
/// once, before the app runs; later calls do nothing. Headless renders and `Gpu::headless`
/// don't report.
pub fn on_gpu(f: impl Fn(GpuEvent) + Send + Sync + 'static) {
    HOOK.set(Box::new(f)).ok();
}

/// The monotonic instant when Rune first created a real, non-headless, non-`Noop` GPU device
/// (for a window, overlay, [`warm_gpu`](crate::warm_gpu), [`prewarm_gpu`](crate::prewarm_gpu),
/// [`Gpu::from_device`](crate::Gpu::from_device), or
/// [`Gpu::try_from_wgpu`](crate::Gpu::try_from_wgpu)).
///
/// Returns `None` before any such device has been created, and ignores headless/offscreen
/// devices (`Gpu::headless`, `Gpu::try_new(_, None)`) as well as wgpu's `Noop` backend. Once
/// recorded, the instant remains fixed at that first creation across any later device recreations.
pub fn gpu_ready_instant() -> Option<crate::time::Instant> {
    READY_INSTANT.get()
}

#[doc(hidden)] pub fn record_ready(draws_surfaces: bool, backend: rune_gpu::Backend) {
    if draws_surfaces {
        crate::app::crash::record_backend(backend);
    }
    let _ = READY_INSTANT.record_if(draws_surfaces, backend, crate::time::now);
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn starting() {
    WAITING.store(true, Ordering::Release);
    if let Some(hook) = HOOK.get() { hook(GpuEvent::Starting); }
}

/// After every present; reports only the first after a `starting`.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn presented() {
    if WAITING.load(Ordering::Relaxed) && WAITING.swap(false, Ordering::AcqRel) && let Some(hook) = HOOK.get() {
        hook(GpuEvent::Drew);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// One `Drew` per `Starting`, however many frames present.
    #[test]
    fn the_first_present_after_a_device_starts_reports_drew() {
        static HEARD: Mutex<Vec<GpuEvent>> = Mutex::new(Vec::new());
        on_gpu(|event| HEARD.lock().unwrap().push(event));
        presented();
        starting();
        presented();
        presented();
        starting();
        presented();
        // No other unit test makes a surface's device or presents a frame.
        use GpuEvent::*;
        assert_eq!(*HEARD.lock().unwrap(), [Starting, Drew, Starting, Drew]);
    }

    #[test]
    fn gpu_ready_instant_records_once_for_first_real_non_headless_non_noop_device() {
        use std::time::Duration;
        let slot = ReadyInstant::new();
        let t0 = crate::time::now();
        let t1 = t0 + Duration::from_millis(25);
        let t2 = t0 + Duration::from_millis(80);

        assert_eq!(slot.get(), None);

        // Headless devices on real backends are ignored.
        for backend in [rune_gpu::Backend::Dx12, rune_gpu::Backend::Vulkan, rune_gpu::Backend::Metal, rune_gpu::Backend::Gl, rune_gpu::Backend::BrowserWebGpu] {
            assert!(!slot.record_if(false, backend, || t0));
            assert_eq!(slot.get(), None);
        }

        // Noop backend is ignored even when draws_surfaces is true.
        assert!(!slot.record_if(true, rune_gpu::Backend::Noop, || t0));
        assert_eq!(slot.get(), None);

        // First real non-headless, non-Noop device wins and stays fixed across later recreations.
        assert!(slot.record_if(true, rune_gpu::Backend::Dx12, || t1));
        assert_eq!(slot.get(), Some(t1));
        assert!(!slot.record_if(true, rune_gpu::Backend::Vulkan, || t2));
        assert_eq!(slot.get(), Some(t1));
    }

    #[test]
    fn public_gpu_ready_instant_is_monotonic_and_stable_once_recorded() {
        record_ready(true, rune_gpu::Backend::Dx12);
        let first = crate::gpu_ready_instant().expect("real surface device records gpu_ready_instant");
        record_ready(true, rune_gpu::Backend::Vulkan);
        assert_eq!(crate::gpu_ready_instant(), Some(first));
    }
}
