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
const DEFAULT: GpuBackend = if cfg!(all(target_os = "macos", feature = "metal-backend")) { GpuBackend::Metal } else { GpuBackend::Wgpu };

/// The wgpu backends Rune creates instances for and enumerates adapters on: DX12 alone on
/// Windows (the backend that composites transparent surfaces, avoiding Vulkan ICD probing and
/// broken vendor drivers), and all wgpu backends elsewhere.
pub const fn default_wgpu_backends() -> wgpu::Backends {
    default_wgpu_backends_for(cfg!(target_os = "windows"))
}

/// Target-parameterized form of [`default_wgpu_backends`] for cross-platform tests.
pub(crate) const fn default_wgpu_backends_for(windows: bool) -> wgpu::Backends {
    if windows { wgpu::Backends::DX12 } else { wgpu::Backends::all() }
}

/// Parses an explicit wgpu backend override from `RUNE_GPU_BACKEND` (`"gl"` or `"gles"`,
/// case-insensitive). Returns `None` for `"wgpu"`, `"metal"`, unset, or unrecognized values.
pub fn wgpu_backends_override_for(env: Option<&str>) -> Option<wgpu::Backends> {
    match env.map(str::trim) {
        Some(val) if val.eq_ignore_ascii_case("gl") || val.eq_ignore_ascii_case("gles") => {
            Some(wgpu::Backends::GL)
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
) -> wgpu::Backends {
    if gles_enabled && let Some(backends) = wgpu_backends_override_for(env) {
        return backends;
    }
    if linux {
        return wgpu::Backends::VULKAN;
    }
    default_wgpu_backends_for(windows)
}

/// The initial wgpu backend mask for instance creation: honors `RUNE_GPU_BACKEND=gl` / `gles`
/// on Linux and Android (where `wgpu/gles` is compiled in), keeps Linux strictly
/// `Backends::VULKAN` by default so healthy Vulkan machines never eagerly initialize EGL (GL
/// fallback is created lazily only when no usable hardware Vulkan adapter exists), and uses
/// [`default_wgpu_backends`] elsewhere.
pub fn active_wgpu_backends() -> wgpu::Backends {
    active_wgpu_backends_for(
        cfg!(target_os = "windows"),
        cfg!(target_os = "linux"),
        cfg!(any(target_os = "linux", target_os = "android")),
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
    linux_lazy_gl_enabled_for(cfg!(target_os = "linux"), env().as_deref())
}

/// Ordered single-backend wgpu masks probed sequentially for Android `ANativeWindow` surfaces:
/// Vulkan first, then GLES. Using a separate cached `wgpu::Instance` per backend ensures Vulkan
/// and EGL never attach HAL surfaces to the same `ANativeWindow` concurrently (`EGL_BAD_ALLOC`).
pub const ANDROID_SURFACE_BACKENDS: [wgpu::Backends; 2] = [
    wgpu::Backends::VULKAN,
    wgpu::Backends::GL,
];

/// Returns `true` when `expected` selects exactly one wgpu backend bit and `adapter_backend`
/// matches it, rejecting both cross-backend pairings and combined backend masks.
pub fn single_backend_matches(adapter_backend: wgpu::Backend, expected: wgpu::Backends) -> bool {
    expected.bits().count_ones() == 1 && expected.contains(wgpu::Backends::from(adapter_backend))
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
pub fn native_instance(instance: &wgpu::Instance) -> bool {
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

/// The OS's major version (`kern.osproductversion`), read once.
#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
fn os_major() -> Option<u32> {
    static MAJOR: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *MAJOR.get_or_init(|| {
        let mut buf = [0u8; 32];
        let mut len = buf.len();
        // SAFETY: sysctlbyname writes at most `len` bytes into `buf` and the length it wrote into `len`.
        #[allow(unsafe_code)]
        let ok = unsafe { libc::sysctlbyname(c"kern.osproductversion".as_ptr(), buf.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0) } == 0;
        if !ok { return None; }
        String::from_utf8_lossy(&buf[..len.saturating_sub(1)]).split('.').next()?.trim().parse().ok()
    })
}

#[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
fn os_major() -> Option<u32> { None }

/// What `RUNE_GPU_LOG` calls the backend `adapter` is on.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn label(adapter: &wgpu::Adapter) -> &'static str {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    if crate::metal::owns_adapter(adapter) {
        return "rune backend";
    }
    let _ = adapter;
    "wgpu"
}

/// Whether `device` is the native Metal backend's.
pub fn native(device: &wgpu::Device) -> bool {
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
pub fn free_features(adapter: &wgpu::Adapter) -> wgpu::Features {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    if crate::metal::owns_adapter(adapter) {
        return adapter.features() - wgpu::Features::all_experimental_mask();
    }
    let _ = adapter;
    // Dmabuf frames from other processes (`native_surface::linux`): extensions the device enables
    // whenever the driver has them; the feature only lets wgpu import with them.
    #[cfg(target_os = "linux")]
    return wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF;
    #[cfg(not(target_os = "linux"))]
    wgpu::Features::empty()
}

/// The features the last compositor that fell back to wgpu wanted and the native backend lacks.
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(dead_code))]
static MISSING: std::sync::Mutex<wgpu::Features> = std::sync::Mutex::new(wgpu::Features::empty());

/// Requested features absent from `native`, ignoring experimental bits unless opted in.
#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
fn missing_for_native(
    wanted: wgpu::Features,
    native: wgpu::Features,
    experimental: wgpu::ExperimentalFeatures,
) -> wgpu::Features {
    crate::experimental::filter_with(wanted, experimental) - native
}

/// Whether a GPU for a compositor that wants `wanted` draws with wgpu instead of the native
/// backend: only when the native backend is the default, neither the app nor the environment
/// asked for it, and it lacks one of `wanted`'s effective (experimental-filtered) features.
/// Says so once.
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(unused_variables))]
pub fn wgpu_for(wanted: wgpu::Features) -> bool {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    {
        let missing = missing_for_native(wanted, crate::metal::FEATURES, crate::experimental::current());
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
pub fn describe(device: &wgpu::Device) -> String {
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
        non_apple_reason_for(cfg!(any(target_os = "linux", target_os = "android")), env().as_deref())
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
    missing: wgpu::Features,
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
pub fn serves(device: &wgpu::Device, wanted: wgpu::Features) -> bool {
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
fn report_metal_feature_missing() {
    emit_backend_degraded(
        rune_core::diagnostic::DiagnosticCode::GpuBackendFeatureMissing,
        "GpuBackend::Metal needs Rune's `metal-backend` feature; drawing with wgpu",
    );
}

fn report_metal_unavailable(reason: &str) {
    emit_backend_degraded(
        rune_core::diagnostic::DiagnosticCode::GpuBackendUnavailable,
        &format!("Rune's Metal backend could not initialize ({reason}); drawing with wgpu"),
    );
}

#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
fn report_metal_os_unsupported() {
    emit_backend_degraded(
        rune_core::diagnostic::DiagnosticCode::GpuBackendOsUnsupported,
        &format!("Rune's Metal backend needs macOS {MACOS_FLOOR} or iOS {IOS_FLOOR}; drawing with wgpu"),
    );
}

#[cfg_attr(not(any(test, all(target_vendor = "apple", feature = "metal-backend"))), allow(dead_code))]
fn report_metal_feature_fallback(missing: wgpu::Features) {
    emit_backend_degraded(
        rune_core::diagnostic::DiagnosticCode::GpuBackendFeatureFallback,
        &format!("the compositor wants {missing}, which Rune's Metal backend lacks; drawing with wgpu"),
    );
}

#[cfg(test)]
mod tests {
    use super::{
        ANDROID_SURFACE_BACKENDS, DEFAULT, GpuBackend, active_wgpu_backends_for,
        default_wgpu_backends, default_wgpu_backends_for, defaulted, gate,
        linux_lazy_gl_enabled_for, non_apple_reason_for, reason_for, resolve,
        single_backend_matches, wgpu_backends_override_for,
    };

    #[test]
    fn default_wgpu_backends_restricts_windows_to_dx12() {
        assert_eq!(default_wgpu_backends_for(true), wgpu::Backends::DX12);
        assert!(!default_wgpu_backends_for(true).contains(wgpu::Backends::VULKAN));
        assert!(!default_wgpu_backends_for(true).contains(wgpu::Backends::GL));
        assert_eq!(default_wgpu_backends_for(false), wgpu::Backends::all());
        #[cfg(target_os = "windows")]
        assert_eq!(default_wgpu_backends(), wgpu::Backends::DX12);
        #[cfg(not(target_os = "windows"))]
        assert_eq!(default_wgpu_backends(), wgpu::Backends::all());
    }

    #[test]
    fn android_surface_backends_orders_vulkan_before_gl_as_single_backends() {
        assert_eq!(ANDROID_SURFACE_BACKENDS, [wgpu::Backends::VULKAN, wgpu::Backends::GL]);
        for backend in ANDROID_SURFACE_BACKENDS {
            assert_eq!(backend.bits().count_ones(), 1, "each Android surface probe must enable one backend: {backend:?}");
        }
    }

    #[test]
    fn single_backend_matches_accepts_exact_and_rejects_mismatched_or_mixed() {
        assert!(single_backend_matches(wgpu::Backend::Vulkan, wgpu::Backends::VULKAN));
        assert!(single_backend_matches(wgpu::Backend::Gl, wgpu::Backends::GL));
        assert!(!single_backend_matches(wgpu::Backend::Gl, wgpu::Backends::VULKAN));
        assert!(!single_backend_matches(wgpu::Backend::Vulkan, wgpu::Backends::GL));
        assert!(!single_backend_matches(wgpu::Backend::Vulkan, wgpu::Backends::VULKAN | wgpu::Backends::GL));
        assert!(!single_backend_matches(wgpu::Backend::Gl, wgpu::Backends::all()));
        assert!(!single_backend_matches(wgpu::Backend::Vulkan, wgpu::Backends::empty()));
    }

    #[test]
    fn the_native_backend_falls_back_to_wgpu_below_its_os_floor() {
        let floor = if cfg!(target_os = "ios") { 16 } else { 13 };
        assert_eq!(gate(GpuBackend::Metal, Some(floor - 2), false), GpuBackend::Wgpu, "macOS 11 / iOS 14");
        assert_eq!(gate(GpuBackend::Metal, Some(floor - 1), false), GpuBackend::Wgpu, "macOS 12 / iOS 15");
        assert_eq!(gate(GpuBackend::Metal, Some(floor), false), GpuBackend::Metal);
        assert_eq!(gate(GpuBackend::Metal, Some(26), false), GpuBackend::Metal);
        assert_eq!(gate(GpuBackend::Metal, None, false), GpuBackend::Metal, "an unknown version keeps the choice");
        assert_eq!(gate(GpuBackend::Wgpu, Some(11), false), GpuBackend::Wgpu);
    }

    #[test]
    fn the_native_backend_falls_back_to_wgpu_when_latched_unavailable() {
        let floor = if cfg!(target_os = "ios") { 16 } else { 13 };
        assert_eq!(gate(GpuBackend::Metal, Some(floor), true), GpuBackend::Wgpu);
        assert_eq!(gate(GpuBackend::Metal, Some(26), true), GpuBackend::Wgpu);
        assert_eq!(gate(GpuBackend::Metal, None, true), GpuBackend::Wgpu);
        assert_eq!(gate(GpuBackend::Wgpu, Some(26), true), GpuBackend::Wgpu);
    }

    #[test]
    fn describe_reason_reports_unavailable_native_metal_even_when_app_or_env_chose_metal() {
        let floor = if cfg!(target_os = "ios") { 16 } else { 13 };
        let why = Some("Metal device does not support MTLSharedEvent");
        let empty = wgpu::Features::empty();
        assert_eq!(
            reason_for(false, None, Some(GpuBackend::Metal), GpuBackend::Metal, Some(floor + 1), why, empty),
            "Rune's Metal backend unavailable: Metal device does not support MTLSharedEvent",
        );
        assert_eq!(
            reason_for(false, None, None, GpuBackend::Metal, Some(floor + 1), why, empty),
            "Rune's Metal backend unavailable: Metal device does not support MTLSharedEvent",
        );
        assert_eq!(
            reason_for(false, Some("metal"), None, GpuBackend::Wgpu, Some(floor + 1), why, empty),
            "Rune's Metal backend unavailable: Metal device does not support MTLSharedEvent",
        );
        // Explicit wgpu opt-out keeps its own reason even if Metal was latched unavailable.
        assert_eq!(
            reason_for(false, Some("wgpu"), Some(GpuBackend::Metal), GpuBackend::Metal, Some(floor + 1), why, empty),
            "RUNE_GPU_BACKEND=wgpu",
        );
        assert_eq!(
            reason_for(false, None, Some(GpuBackend::Wgpu), GpuBackend::Metal, Some(floor + 1), why, empty),
            "App::gpu_backend chose it",
        );
    }

    #[test]
    fn the_environment_overrides_the_app() {
        assert_eq!(resolve(None, Some(GpuBackend::Metal)), GpuBackend::Metal);
        assert_eq!(resolve(Some("wgpu"), Some(GpuBackend::Metal)), GpuBackend::Wgpu);
        assert_eq!(resolve(Some("metal"), Some(GpuBackend::Wgpu)), GpuBackend::Metal);
        assert_eq!(resolve(Some(""), Some(GpuBackend::Metal)), GpuBackend::Metal);
    }

    #[test]
    fn an_app_that_chooses_wgpu_keeps_it_over_the_default() {
        assert_eq!(resolve(None, Some(GpuBackend::Wgpu)), GpuBackend::Wgpu);
        assert_eq!(resolve(None, None), DEFAULT);
        assert_eq!(resolve(Some("bogus"), None), DEFAULT);
        assert!(defaulted(None, None));
        assert!(!defaulted(None, Some(GpuBackend::Metal)));
        assert!(!defaulted(Some("metal"), None));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_draws_with_the_native_backend_by_default_with_the_feature() {
        let expected = if cfg!(feature = "metal-backend") { GpuBackend::Metal } else { GpuBackend::Wgpu };
        assert_eq!(DEFAULT, expected);
    }

    #[test]
    fn backend_fallback_sites_emit_structured_degraded_diagnostics() {
        use rune_core::diagnostic::{DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem, tap_diagnostics};
        use std::sync::{Arc, Mutex};

        let tid = std::thread::current().id();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let _guard = tap_diagnostics(move |diag| {
            if std::thread::current().id() == tid {
                sink.lock().unwrap().push((
                    diag.subsystem(),
                    diag.severity(),
                    diag.code(),
                    diag.window().map(str::to_owned),
                    diag.message().to_owned(),
                ));
            }
        });

        super::report_metal_feature_missing();
        super::report_metal_unavailable("no MTLSharedEvent");
        super::report_metal_os_unsupported();
        super::report_metal_feature_fallback(wgpu::Features::POLYGON_MODE_LINE);

        let list = seen.lock().unwrap();
        assert_eq!(list.len(), 4);
        assert_eq!(list[0].2, DiagnosticCode::GpuBackendFeatureMissing);
        assert!(list[0].4.contains("metal-backend"));
        assert_eq!(list[1].2, DiagnosticCode::GpuBackendUnavailable);
        assert!(list[1].4.contains("no MTLSharedEvent"));
        assert_eq!(list[2].2, DiagnosticCode::GpuBackendOsUnsupported);
        assert!(list[2].4.contains("macOS 13"));
        assert_eq!(list[3].2, DiagnosticCode::GpuBackendFeatureFallback);
        assert!(list[3].4.contains("POLYGON_MODE_LINE"));
        for item in list.iter() {
            assert_eq!(item.0, DiagnosticSubsystem::Gpu);
            assert_eq!(item.1, DiagnosticSeverity::Degraded);
            assert_eq!(item.3, None);
        }
    }

    #[test]
    #[allow(unsafe_code)]
    fn missing_for_native_ignores_experimental_bits_unless_opted_in() {
        let native = wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::IMMEDIATES;
        let ray = wgpu::Features::EXPERIMENTAL_RAY_QUERY;
        let line = wgpu::Features::POLYGON_MODE_LINE;
        let disabled = wgpu::ExperimentalFeatures::disabled();
        // SAFETY: Pure bitmask test; no GPU device or experimental operation is invoked.
        let enabled = unsafe { wgpu::ExperimentalFeatures::enabled() };

        assert_eq!(super::missing_for_native(ray, native, disabled), wgpu::Features::empty());
        assert_eq!(super::missing_for_native(ray | line, native, disabled), line);
        assert_eq!(super::missing_for_native(ray, native, enabled), ray);
        assert_eq!(super::missing_for_native(ray | line, native, enabled), ray | line);
    }

    #[test]
    fn rune_gpu_backend_gl_and_gles_select_gl_and_linux_default_is_vulkan_only() {
        for value in ["gl", "gles", "GL", "GLES", " gl ", " Gles "] {
            assert_eq!(wgpu_backends_override_for(Some(value)), Some(wgpu::Backends::GL), "{value:?}");
            // Linux (linux = true, gles_enabled = true): forces Backends::GL and disables lazy fallback.
            assert_eq!(active_wgpu_backends_for(false, true, true, Some(value)), wgpu::Backends::GL, "{value:?}");
            assert!(!linux_lazy_gl_enabled_for(true, Some(value)), "{value:?}");
            // Android (linux = false, gles_enabled = true): forces Backends::GL.
            assert_eq!(active_wgpu_backends_for(false, false, true, Some(value)), wgpu::Backends::GL, "{value:?}");
            // Windows (windows = true, linux = false, gles_enabled = false): stays strictly DX12.
            assert_eq!(active_wgpu_backends_for(true, false, false, Some(value)), wgpu::Backends::DX12, "{value:?}");
            // Apple / non-GLES targets: stays Backends::all().
            assert_eq!(active_wgpu_backends_for(false, false, false, Some(value)), wgpu::Backends::all(), "{value:?}");
            // Never routes to native Metal and does not count as defaulted.
            assert_eq!(resolve(Some(value), Some(GpuBackend::Metal)), GpuBackend::Wgpu, "{value:?}");
            assert!(!defaulted(Some(value), None), "{value:?}");
        }
        for value in [None, Some(""), Some("wgpu"), Some("metal"), Some("vulkan"), Some("bogus")] {
            assert_eq!(wgpu_backends_override_for(value), None, "{value:?}");
            // Default Linux initial backend set is strictly Backends::VULKAN (never includes GL!).
            let linux_default = active_wgpu_backends_for(false, true, true, value);
            assert_eq!(linux_default, wgpu::Backends::VULKAN, "{value:?}");
            assert!(!linux_default.contains(wgpu::Backends::GL), "{value:?}");
            assert!(linux_lazy_gl_enabled_for(true, value), "{value:?}");
            assert!(!linux_lazy_gl_enabled_for(false, value), "{value:?}");
            // Android without override stays Backends::all(); Windows stays strictly DX12.
            assert_eq!(active_wgpu_backends_for(false, false, true, value), wgpu::Backends::all(), "{value:?}");
            assert_eq!(active_wgpu_backends_for(true, false, false, value), wgpu::Backends::DX12, "{value:?}");
        }
        #[cfg(target_os = "linux")]
        if wgpu_backends_override_for(super::env().as_deref()).is_none() {
            assert_eq!(super::active_wgpu_backends(), wgpu::Backends::VULKAN);
            assert!(!super::active_wgpu_backends().contains(wgpu::Backends::GL));
        }
        assert_eq!(non_apple_reason_for(true, Some("gl")), "RUNE_GPU_BACKEND=gl");
        assert_eq!(non_apple_reason_for(true, Some(" GLES ")), "RUNE_GPU_BACKEND=gles");
        assert_eq!(non_apple_reason_for(false, Some("gl")), "");
        assert_eq!(non_apple_reason_for(true, Some("wgpu")), "");
        assert_eq!(non_apple_reason_for(true, None), "");
    }
}
