//! Which backend an Apple app draws with: Rune's native Metal backend (`metal-backend`, on by
//! default, and the default on macOS), or wgpu's.

use std::sync::atomic::{AtomicU8, Ordering};

/// The GPU backend an app draws with on macOS (`App::gpu_backend`) and iOS (`prewarm_gpu_on`, before
/// the first `embed::LayerHost`). Elsewhere wgpu picks one.
///
/// A Mac app that chooses neither draws with `Metal` when Rune's `metal-backend` feature is on (it
/// is by default), and with `Wgpu` when it's off; an iOS app draws with `Wgpu`. `Default` stays `Wgpu`; passing it to
/// `App::gpu_backend` opts out of the native backend.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GpuBackend {
    /// wgpu's Metal backend.
    #[default]
    Wgpu,
    /// Rune's native Metal backend, with Rune's `metal-backend` feature; without it, wgpu.
    Metal,
}

const UNSET: u8 = 0;
const WGPU: u8 = 1;
const METAL: u8 = 2;

/// What the app chose: nothing yet, `Wgpu` or `Metal`.
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(dead_code))]
static CHOSEN: AtomicU8 = AtomicU8::new(UNSET);

/// The backend an app that chooses none draws with: the native one on macOS with the feature.
const DEFAULT: GpuBackend = if cfg!(all(target_os = "macos", feature = "metal-backend"))
    || cfg!(all(target_vendor = "apple", feature = "metal-backend", not(feature = "wgpu-metal-fallback")))
{
    GpuBackend::Metal
} else {
    GpuBackend::Wgpu
};

/// The wgpu backends Rune creates instances for and enumerates adapters on: DX12 alone on
/// Windows (the backend that composites transparent surfaces, avoiding Vulkan ICD probing and
/// broken vendor drivers), and all wgpu backends elsewhere.
pub const fn default_wgpu_backends() -> crate::Backends {
    default_wgpu_backends_for(cfg!(target_os = "windows"))
}

/// Target-parameterized form of [`default_wgpu_backends`] for cross-platform tests.
pub(crate) const fn default_wgpu_backends_for(windows: bool) -> crate::Backends {
    if windows { crate::Backends::DX12 } else { crate::Backends::all() }
}

/// Parses an explicit wgpu backend override from `RUNE_GPU_BACKEND` (`"gl"` or `"gles"`,
/// case-insensitive). Returns `None` for `"wgpu"`, `"metal"`, unset, or unrecognized values.
pub fn wgpu_backends_override_for(env: Option<&str>) -> Option<crate::Backends> {
    match env.map(str::trim) {
        Some(val) if val.eq_ignore_ascii_case("gl") || val.eq_ignore_ascii_case("gles") => {
            Some(crate::Backends::GL)
        }
        _ => None,
    }
}

/// Target-parameterized form of [`active_wgpu_backends`] for cross-platform tests.
/// - Windows: strictly `Backends::DX12`.
/// - Linux: `Backends::GL` when `RUNE_GPU_BACKEND=gl` / `gles`, otherwise strictly
///   `Backends::VULKAN` so healthy Vulkan hosts never load `libEGL` or initialize EGL at startup.
/// - Android (`gles_enabled && !linux`): `Backends::GL` when `RUNE_GPU_BACKEND=gl` / `gles`,
///   otherwise [`default_wgpu_backends_for`].
/// - Other targets: [`default_wgpu_backends_for`].
pub fn active_wgpu_backends_for(
    windows: bool,
    linux: bool,
    gles_enabled: bool,
    env: Option<&str>,
) -> crate::Backends {
    if gles_enabled && let Some(backends) = wgpu_backends_override_for(env) {
        return backends;
    }
    if linux {
        return crate::Backends::VULKAN;
    }
    default_wgpu_backends_for(windows)
}

/// The initial wgpu backend mask for instance creation: honors `RUNE_GPU_BACKEND=gl` / `gles`
/// on Linux and Android (where `wgpu/gles` is compiled in), keeps Linux strictly
/// `Backends::VULKAN` by default so healthy Vulkan machines never eagerly initialize EGL (GL
/// fallback is created lazily only when no usable hardware Vulkan adapter exists), and uses
/// [`default_wgpu_backends`] elsewhere.
pub fn active_wgpu_backends() -> crate::Backends {
    if cfg!(direct_vulkan) {
        return crate::Backends::VULKAN;
    }
    active_wgpu_backends_for(
        cfg!(target_os = "windows"),
        cfg!(target_os = "linux"),
        cfg!(any(all(target_os = "linux", feature = "gles"), target_os = "android")),
        env().as_deref(),
    )
}

/// Target-parameterized form of [`linux_lazy_gl_enabled`] for cross-platform tests.
pub fn linux_lazy_gl_enabled_for(linux: bool, env: Option<&str>) -> bool {
    linux && wgpu_backends_override_for(env).is_none()
}

/// Whether Linux lazy GL/GLES fallback should probe a `Backends::GL` instance when the
/// Vulkan-only pass finds no usable hardware Vulkan adapter.
pub fn linux_lazy_gl_enabled() -> bool {
    if cfg!(direct_vulkan) {
        return false;
    }
    linux_lazy_gl_enabled_for(cfg!(all(target_os = "linux", feature = "gles")), env().as_deref())
}

/// Ordered single-backend wgpu masks probed sequentially for Android `ANativeWindow` surfaces:
/// Vulkan first, then GLES. Using a separate cached `wgpu::Instance` per backend ensures Vulkan
/// and EGL never attach HAL surfaces to the same `ANativeWindow` concurrently (`EGL_BAD_ALLOC`).
pub const ANDROID_SURFACE_BACKENDS: [crate::Backends; 2] = [
    crate::Backends::VULKAN,
    crate::Backends::GL,
];

/// Returns `true` when `expected` selects exactly one wgpu backend bit and `adapter_backend`
/// matches it, rejecting both cross-backend pairings and combined backend masks.
pub fn single_backend_matches(adapter_backend: crate::Backend, expected: crate::Backends) -> bool {
    expected.bits().count_ones() == 1 && expected.contains(crate::Backends::from(adapter_backend))
}

/// Makes GPUs from now on with `backend`, process-wide. Returns `true` when the active backend
/// changed, so a caller with a prewarm running on the old backend can start it over.
#[cfg_attr(not(target_vendor = "apple"), allow(unused_variables))]
pub fn choose(backend: GpuBackend) -> bool {
    #[cfg(all(target_vendor = "apple", not(feature = "metal-backend")))]
    if backend == GpuBackend::Metal {
        report_metal_feature_missing();
    }
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    {
        let before = current();
        CHOSEN.store(match backend { GpuBackend::Wgpu => WGPU, GpuBackend::Metal => METAL }, Ordering::Relaxed);
        current() != before
    }
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
    false
}

fn chosen() -> Option<GpuBackend> {
    match CHOSEN.load(Ordering::Relaxed) {
        WGPU => Some(GpuBackend::Wgpu),
        METAL => Some(GpuBackend::Metal),
        _ => None,
    }
}

fn env() -> Option<String> {
    rune_core::env::var("RUNE_GPU_BACKEND")
}

/// Reason Rune's native Metal backend could not initialize on this host (for example, a driver
/// without `MTLSharedEvent`). Once latched, subsequent GPUs draw with wgpu directly.
static UNAVAILABLE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Whether `instance` is Rune's native Metal backend's.
pub fn native_instance(instance: &crate::Instance) -> bool {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    return crate::metal::owns_instance(instance);
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
    {
        let _ = instance;
        false
    }
}

/// Latches that Rune's native Metal backend could not initialize on this host (for example, a
/// driver without `MTLSharedEvent`) so subsequent GPUs draw with wgpu directly. Logs once.
pub fn mark_metal_unavailable(reason: impl Into<String>) {
    latch_metal_unavailable(reason.into());
}

/// Non-generic cold body of [`mark_metal_unavailable`]. The reason moves into the latch and is
/// read back from it, so the first reason is never cloned and a later one is dropped unreported.
#[cold]
#[inline(never)]
fn latch_metal_unavailable(reason: String) {
    if UNAVAILABLE.set(reason).is_ok()
        && let Some(reason) = UNAVAILABLE.get()
    {
        report_metal_unavailable(reason);
    }
}

/// Why Rune's native Metal backend was latched unavailable on this host, if it was.
pub fn unavailable_reason() -> Option<&'static str> {
    UNAVAILABLE.get().map(String::as_str)
}

/// The backend GPUs are made with: `RUNE_GPU_BACKEND` (`wgpu` or `metal`) over the app's
/// choice, over the default.
pub fn current() -> GpuBackend {
    let requested = resolve(env().as_deref(), chosen());
    let unavailable = UNAVAILABLE.get().is_some();
    let backend = gate(requested, os_major(), unavailable);
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    if backend == GpuBackend::Wgpu && requested == GpuBackend::Metal && !unavailable && !defaulted(env().as_deref(), chosen()) {
        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            report_metal_os_unsupported();
        }
    }
    backend
}

/// The oldest macOS and iOS the native backend runs on: it writes MSL 3.0, and its precompiled
/// libraries are built for macOS 13 and iOS 16.
const MACOS_FLOOR: u32 = 13;
const IOS_FLOOR: u32 = 16;

/// `backend`, or wgpu when it is the native one and either the host driver failed native Metal
/// initialization (`unavailable`) or the OS (`os_major`) is older than it runs on. An unknown
/// version (`None`) keeps `backend` unless `unavailable`.
fn gate(backend: GpuBackend, os_major: Option<u32>, unavailable: bool) -> GpuBackend {
    if backend == GpuBackend::Metal && unavailable {
        return GpuBackend::Wgpu;
    }
    let floor = if cfg!(target_os = "ios") { IOS_FLOOR } else { MACOS_FLOOR };
    match os_major {
        Some(major) if backend == GpuBackend::Metal && major < floor => GpuBackend::Wgpu,
        _ => backend,
    }
}

/// The OS's major version (`kern.osproductversion`), cached by [`procwatch::os_version`].
#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
fn os_major() -> Option<u32> {
    procwatch::os_version().and_then(procwatch::OsVersion::major)
}

#[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
fn os_major() -> Option<u32> { None }

/// What `RUNE_GPU_LOG` calls the backend `adapter` is on.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn label(adapter: &crate::Adapter) -> &'static str {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    if crate::metal::owns_adapter(adapter) {
        return "rune backend";
    }
    let _ = adapter;
    "wgpu"
}

/// Whether `device` is the native Metal backend's.
pub fn native(device: &crate::Device) -> bool {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    return crate::metal::raw_device(device).is_some();
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
    {
        let _ = device;
        false
    }
}

/// Features a device on `adapter` gets whether or not a compositor asks: all the native backend
/// offers on that adapter, which cost it nothing, so a prewarmed device serves any compositor it
/// can draw for.
pub fn free_features(adapter: &crate::Adapter) -> crate::Features {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    if crate::metal::owns_adapter(adapter) {
        return adapter.features() - crate::Features::all_experimental_mask();
    }
    let _ = adapter;
    // Dmabuf frames from other processes (`native_surface::linux`): extensions the device enables
    // whenever the driver has them; the feature only lets wgpu import with them.
    #[cfg(target_os = "linux")]
    return crate::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF;
    #[cfg(not(target_os = "linux"))]
    crate::Features::empty()
}

/// The features the last compositor that fell back to wgpu wanted and the native backend lacks.
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(dead_code))]
static MISSING: std::sync::Mutex<crate::Features> = std::sync::Mutex::new(crate::Features::empty());

/// Requested features absent from `native`, ignoring experimental bits unless opted in.
#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend", feature = "wgpu-metal-fallback"))), allow(dead_code))]
fn missing_for_native(
    wanted: crate::Features,
    native: crate::Features,
    experimental: crate::ExperimentalFeatures,
) -> crate::Features {
    crate::experimental::filter_with(wanted, experimental) - native
}

/// Whether a GPU for a compositor that wants `wanted` draws with wgpu instead of the native
/// backend: only when the native backend is the default, neither the app nor the environment
/// asked for it, and it lacks one of `wanted`'s effective (experimental-filtered) features.
/// Says so once.
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend", feature = "wgpu-metal-fallback")), allow(unused_variables))]
pub fn wgpu_for(wanted: crate::Features) -> bool {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend", feature = "wgpu-metal-fallback"))]
    {
        #[cfg(direct_metal)]
        let native_features = crate::metal::exports::convert::from_wgpu_features(crate::metal::FEATURES);
        #[cfg(not(direct_metal))]
        let native_features = crate::metal::FEATURES;
        let missing = missing_for_native(wanted, native_features, crate::experimental::current());
        if !missing.is_empty() && DEFAULT == GpuBackend::Metal && defaulted(env().as_deref(), chosen()) {
            *MISSING.lock().unwrap_or_else(|e| e.into_inner()) = missing;
            static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !SAID.swap(true, Ordering::Relaxed) {
                report_metal_feature_fallback(missing);
            }
            return true;
        }
    }
    false
}

/// Which backend draws on `device`, on which GPU, and why, for an app's log: "Rune's Metal
/// backend on Apple M4 (the default)", or "wgpu Metal on Apple M4 (a compositor wants
/// POLYGON_MODE_LINE, which Rune's Metal backend lacks)". A window's compositor gets its device in
/// `compose::Frame::device`. `RUNE_GPU_LOG=1` prints it for each window and overlay GPU Rune makes.
pub fn describe(device: &crate::Device) -> String {
    let info = device.adapter_info();
    let is_native = native(device);
    // Borrows the fixed native label instead of allocating it; only wgpu's needs formatting.
    let backend: std::borrow::Cow<'static, str> =
        if is_native { "Rune's Metal backend".into() } else { format!("wgpu {:?}", info.backend).into() };
    let why = reason(is_native);
    if why.is_empty() { format!("{backend} on {}", info.name) } else { format!("{backend} on {} ({why})", info.name) }
}

/// Why the backend is the native one (`native`) or wgpu's; empty where wgpu is the only one.
fn reason(native: bool) -> String {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    {
        let (env, chosen) = (env(), chosen());
        let missing = *MISSING.lock().unwrap_or_else(|e| e.into_inner());
        reason_for(native, env.as_deref(), chosen, DEFAULT, os_major(), unavailable_reason(), missing)
    }
    #[cfg(all(target_vendor = "apple", not(feature = "metal-backend")))]
    {
        if native { String::new() } else { "Rune's metal-backend feature is off".into() }
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        let _ = native;
        non_apple_reason_for(cfg!(any(all(target_os = "linux", feature = "gles"), target_os = "android")), env().as_deref())
    }
}

#[cfg_attr(all(target_vendor = "apple", not(test)), allow(dead_code))]
fn non_apple_reason_for(gles_enabled: bool, env: Option<&str>) -> String {
    if gles_enabled
        && let Some(raw) = env
        && wgpu_backends_override_for(Some(raw)).is_some()
    {
        const KEY: &str = "RUNE_GPU_BACKEND=";
        let value = raw.trim();
        let mut reason = String::with_capacity(KEY.len() + value.len());
        reason.push_str(KEY);
        reason.push_str(value);
        reason[KEY.len()..].make_ascii_lowercase();
        return reason;
    }
    String::new()
}

#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
fn reason_for(
    native: bool,
    env: Option<&str>,
    chosen: Option<GpuBackend>,
    default_backend: GpuBackend,
    os_major: Option<u32>,
    unavailable: Option<&str>,
    missing: crate::Features,
) -> String {
    let requested = if wgpu_backends_override_for(env).is_some() {
        GpuBackend::Wgpu
    } else {
        match env {
            Some("metal") => GpuBackend::Metal,
            Some("wgpu") => GpuBackend::Wgpu,
            _ => chosen.unwrap_or(default_backend),
        }
    };
    match (native, env, chosen) {
        (true, Some("metal"), _) => "RUNE_GPU_BACKEND=metal".into(),
        (true, _, Some(GpuBackend::Metal)) => "App::gpu_backend chose it".into(),
        (true, ..) => "the default".into(),
        (false, Some("wgpu"), _) => "RUNE_GPU_BACKEND=wgpu".into(),
        (false, _, Some(GpuBackend::Wgpu)) => "App::gpu_backend chose it".into(),
        (false, ..) if requested == GpuBackend::Wgpu => "the default here".into(),
        (false, ..) if gate(GpuBackend::Metal, os_major, false) == GpuBackend::Wgpu => {
            format!("Rune's Metal backend needs macOS {MACOS_FLOOR} or iOS {IOS_FLOOR}")
        }
        (false, ..) if unavailable.is_some() => {
            format!("Rune's Metal backend unavailable: {}", unavailable.unwrap_or_default())
        }
        (false, ..) if !missing.is_empty() => format!("a compositor wants {missing}, which Rune's Metal backend lacks"),
        (false, ..) => String::new(),
    }
}

/// Whether a GPU on `device` serves a compositor that wants `wanted`: false for a native
/// backend device when `wgpu_for(wanted)`.
pub fn serves(device: &crate::Device, wanted: crate::Features) -> bool {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    if crate::metal::raw_device(device).is_some() {
        return !wgpu_for(wanted);
    }
    let _ = (device, wanted);
    true
}

#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(dead_code))]
fn resolve(env: Option<&str>, chosen: Option<GpuBackend>) -> GpuBackend {
    if wgpu_backends_override_for(env).is_some() {
        return GpuBackend::Wgpu;
    }
    match env {
        Some("metal") => GpuBackend::Metal,
        Some("wgpu") => GpuBackend::Wgpu,
        _ => chosen.unwrap_or(DEFAULT),
    }
}

/// Whether the backend is the default one, which neither the environment nor the app chose.
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(dead_code))]
fn defaulted(env: Option<&str>, chosen: Option<GpuBackend>) -> bool {
    wgpu_backends_override_for(env).is_none()
        && !matches!(env, Some("metal" | "wgpu"))
        && chosen.is_none()
}

#[cold]
#[inline(never)]
fn emit_backend_degraded(code: rune_core::diagnostic::DiagnosticCode, message: &str) {
    eprintln!("rune: {message}");
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Gpu,
        rune_core::diagnostic::DiagnosticSeverity::Degraded,
        code,
        None,
        message,
    );
}

#[cfg_attr(not(any(test, all(target_vendor = "apple", not(feature = "metal-backend")))), allow(dead_code))]
#[cold]
#[inline(never)]
fn report_metal_feature_missing() {
    emit_backend_degraded(
        rune_core::diagnostic::DiagnosticCode::GpuBackendFeatureMissing,
        "GpuBackend::Metal needs Rune's `metal-backend` feature; drawing with wgpu",
    );
}

#[cold]
#[inline(never)]
fn report_metal_unavailable(reason: &str) {
    emit_backend_degraded(
        rune_core::diagnostic::DiagnosticCode::GpuBackendUnavailable,
        &format!("Rune's Metal backend could not initialize ({reason}); drawing with wgpu"),
    );
}

#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
#[cold]
#[inline(never)]
fn report_metal_os_unsupported() {
    emit_backend_degraded(
        rune_core::diagnostic::DiagnosticCode::GpuBackendOsUnsupported,
        &format!("Rune's Metal backend needs macOS {MACOS_FLOOR} or iOS {IOS_FLOOR}; drawing with wgpu"),
    );
}

#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend", feature = "wgpu-metal-fallback"))), allow(dead_code))]
#[cold]
#[inline(never)]
fn report_metal_feature_fallback(missing: crate::Features) {
    emit_backend_degraded(
        rune_core::diagnostic::DiagnosticCode::GpuBackendFeatureFallback,
        &format!("the compositor wants {missing}, which Rune's Metal backend lacks; drawing with wgpu"),
    );
}

#[cfg(test)]
#[path = "backend_tests.rs"]
mod tests;
