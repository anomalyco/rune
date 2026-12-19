//! Cross-platform camera permission queries, device enumeration, live capture into
//! [`NativeSurface`](crate::NativeSurface), and headless [`FakeCamera`] test double.
//!
//! Platform backends:
//!
//! - **Apple (`macos-media` / `ios-media`):** `AVCaptureDevice` (`AVMediaTypeVideo`) and
//!   `AVCaptureDeviceDiscoverySession` for permission/enumeration, plus `AVCaptureSession` +
//!   `AVCaptureDeviceInput` + `AVCaptureVideoDataOutput` (`420v` NV12 `CVPixelBuffer`) pushing
//!   zero-copy frames into [`NativeSurface`] from a dedicated serial dispatch queue. Checks a
//!   non-blank `NSCameraUsageDescription` in the main bundle's `Info.plist` before prompting or
//!   starting capture so missing keys return [`MediaPermission::Denied`] /
//!   [`CameraError::PermissionDenied`] instead of terminating the process.
//! - **Web (`wasm32-unknown-unknown`, without `atomics`):**
//!   `navigator.mediaDevices.enumerateDevices()` (`videoinput`) and cached permission queries via
//!   `navigator.permissions.query({ name: "camera" })` under `web-audio`; with `web-video`, live
//!   `navigator.mediaDevices.getUserMedia({ video })` capture through a detached `<video>` element
//!   (`requestVideoFrameCallback` with timer fallback) and `Camera::web_media_stream()` for WebRTC
//!   forwarding. Accessed through `js_sys::Reflect` with no extra `web-sys` features.
//! - **Windows (`windows-media`):** Media Foundation `MFEnumDeviceSources` enumeration and
//!   `IMFSourceReader` live capture loaded dynamically from System32 (`mfplat.dll` / `mf.dll` /
//!   `mfreadwrite.dll`) on a dedicated MTA worker thread, delivering `NV12` / `BGRA8` GPU frames
//!   through `IMFDXGIDeviceManager` + `D3d11FrameBridge` when the presenting adapter LUID matches,
//!   or unpacking `NV12` / `YUY2` / `RGB32` / `ARGB32` on the CPU.
//! - **Linux:** `/sys/class/video4linux/video*` enumeration verified via V4L2 `VIDIOC_QUERYCAP`
//!   (`V4L2_CAP_VIDEO_CAPTURE`), skipping metadata-only nodes such as `/dev/video1`, plus live
//!   capture via runtime-loaded (`dlopen`) GStreamer 1.0 (`v4l2src`, falling back to `pipewiresrc`
//!   when no device ID is requested and no V4L2 capture node exists) pushing `memory:DMABuf` frames
//!   into [`NativeSurface`] with a pooled CPU `NV12` / `BGRA` / `RGBA` fallback.
//! - **Other targets / disabled features:** [`MediaPermission::Restricted`], an empty device list,
//!   and [`CameraError::Unsupported`].
//!
//! When a [`FakeCamera`] is installed on the current thread (via [`FakeCamera::install`]), it
//! always overrides the platform backend until its [`FakeCameraGuard`] is dropped. Otherwise,
//! native headless runs before [`crate::video::enable_playback`] report
//! [`MediaPermission::Granted`], an empty device list, and [`CameraError::Unsupported`] on
//! [`Camera::start`] without touching host hardware (matching [`Recorder`](crate::Recorder) and
//! [`ScreenCapture`](crate::ScreenCapture)).

#![deny(unsafe_code)]

#[cfg(any(
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "ios", feature = "ios-media"),
    test
))]
#[cfg_attr(
    not(any(
        all(target_os = "macos", feature = "macos-media"),
        all(target_os = "ios", feature = "ios-media")
    )),
    allow(dead_code)
)]
mod apple;
mod fake;
#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod linux;
#[cfg(test)]
mod native_tests;
#[cfg(test)]
mod tests;
mod types;
#[cfg(not(any(
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "ios", feature = "ios-media"),
    all(target_os = "windows", feature = "windows-media"),
    target_os = "linux",
    all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(target_feature = "atomics"),
        feature = "web-audio"
    ),
)))]
mod unsupported;
#[cfg(any(
    all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(target_feature = "atomics"),
        feature = "web-audio"
    ),
    test
))]
#[cfg_attr(
    not(all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(target_feature = "atomics"),
        feature = "web-audio"
    )),
    allow(dead_code)
)]
mod web;
#[cfg(any(all(target_os = "windows", feature = "windows-media"), test))]
#[cfg_attr(
    not(all(target_os = "windows", feature = "windows-media")),
    allow(dead_code)
)]
mod windows;

#[cfg(target_os = "linux")]
use self::linux as backend;
#[cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(target_feature = "atomics"),
    feature = "web-audio"
))]
use self::web as backend;
#[cfg(all(target_os = "windows", feature = "windows-media"))]
use self::windows as backend;
#[cfg(any(
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "ios", feature = "ios-media")
))]
use apple as backend;
#[cfg(not(any(
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "ios", feature = "ios-media"),
    all(target_os = "windows", feature = "windows-media"),
    target_os = "linux",
    all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(target_feature = "atomics"),
        feature = "web-audio"
    ),
)))]
use unsupported as backend;

pub use crate::recorder::MediaPermission;
pub use fake::{FakeCamera, FakeCameraGuard};
pub use types::{CameraConfig, CameraDevice, CameraError, CameraPosition};

use crate::lock::lock;
use crate::native_surface::NativeSurface;
use rune_core::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub(super) struct CaptureState {
    stopped: AtomicBool,
    error: Mutex<Option<CameraError>>,
}

impl CaptureState {
    pub(super) fn new() -> Self {
        Self {
            stopped: AtomicBool::new(false),
            error: Mutex::new(None),
        }
    }

    pub(super) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    pub(super) fn mark_stopped(&self) {
        self.stopped.store(true, Ordering::Release);
    }

    pub(super) fn fail(&self, err: CameraError) {
        {
            let mut slot = lock(&self.error);
            if slot.is_none() {
                *slot = Some(err);
            }
        }
        // Release pairs with `Acquire` in `is_stopped` so readers always see the stored error.
        self.stopped.store(true, Ordering::Release);
    }

    pub(super) fn last_error(&self) -> Option<CameraError> {
        lock(&self.error).clone()
    }
}

enum ActiveBackend {
    Fake(#[allow(dead_code)] fake::FakeSessionHandle),
    #[cfg(any(
        all(target_os = "macos", feature = "macos-media"),
        all(target_os = "ios", feature = "ios-media")
    ))]
    Apple(#[allow(dead_code)] apple::AppleSession),
    #[cfg(all(target_os = "windows", feature = "windows-media"))]
    Windows(#[allow(dead_code)] windows::WindowsSession),
    #[cfg(target_os = "linux")]
    Linux(#[allow(dead_code)] linux::LinuxSession),
    #[cfg(all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(target_feature = "atomics"),
        feature = "web-video"
    ))]
    Web(web::WebSessionHandle),
}

struct CameraInner {
    surface: NativeSurface,
    config: CameraConfig,
    state: Arc<CaptureState>,
    backend: Mutex<Option<ActiveBackend>>,
}

impl CameraInner {
    fn stop_inner(&self) {
        self.state.mark_stopped();
        let active = lock(&self.backend).take();
        drop(active);
    }
}

impl Drop for CameraInner {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

/// Active camera capture session streaming frames into a [`NativeSurface`], and entry point for
/// camera permission queries and device discovery.
///
/// Clones share the same underlying capture session and [`NativeSurface`]. Calling
/// [`stop`](Self::stop) or dropping the last clone stops capture and releases platform resources.
///
/// ```
/// use rune_media_av::{Camera, CameraConfig, CameraDevice, CameraPosition, FakeCamera};
///
/// let fake = FakeCamera::new().device(CameraDevice::new(
///     "cam-1",
///     "Built-in Camera",
///     true,
///     CameraPosition::Front,
/// ));
/// let _guard = fake.install();
/// let camera = Camera::start(CameraConfig::new().size(1280, 720).fps(30)).unwrap();
/// assert!(camera.is_active());
/// assert!(!camera.is_stopped());
/// camera.stop();
/// assert!(camera.is_stopped());
/// ```
#[derive(Clone)]
pub struct Camera {
    inner: Arc<CameraInner>,
}

impl fmt::Debug for Camera {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Camera")
            .field("config", &self.inner.config)
            .field("active", &self.is_active())
            .field("last_error", &self.last_error())
            .finish()
    }
}

/// Whether camera queries use the live platform backend: after [`crate::video::enable_playback`]
/// on native hosts, and always in browser builds (which have no headless runtime mode).
fn use_real_devices() -> bool {
    cfg!(all(target_arch = "wasm32", target_os = "unknown")) || crate::video::playback_enabled()
}

#[cfg(any(
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "ios", feature = "ios-media")
))]
fn start_platform(
    config: &CameraConfig,
    surface: &NativeSurface,
    state: Arc<CaptureState>,
) -> Result<ActiveBackend, CameraError> {
    apple::start(config, surface, state).map(ActiveBackend::Apple)
}

#[cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(target_feature = "atomics"),
    feature = "web-video"
))]
fn start_platform(
    config: &CameraConfig,
    surface: &NativeSurface,
    state: Arc<CaptureState>,
) -> Result<ActiveBackend, CameraError> {
    web::start(config, surface, state).map(ActiveBackend::Web)
}

#[cfg(all(target_os = "windows", feature = "windows-media"))]
fn start_platform(
    config: &CameraConfig,
    surface: &NativeSurface,
    state: Arc<CaptureState>,
) -> Result<ActiveBackend, CameraError> {
    windows::start(config, surface, state).map(ActiveBackend::Windows)
}

#[cfg(target_os = "linux")]
fn start_platform(
    config: &CameraConfig,
    surface: &NativeSurface,
    state: Arc<CaptureState>,
) -> Result<ActiveBackend, CameraError> {
    linux::start(config, surface, state).map(ActiveBackend::Linux)
}

#[cfg(not(any(
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "ios", feature = "ios-media"),
    all(target_os = "windows", feature = "windows-media"),
    target_os = "linux",
    all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(target_feature = "atomics"),
        feature = "web-video"
    ),
)))]
fn start_platform(
    _config: &CameraConfig,
    _surface: &NativeSurface,
    _state: Arc<CaptureState>,
) -> Result<ActiveBackend, CameraError> {
    #[cfg(all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(target_feature = "atomics"),
        feature = "web-audio"
    ))]
    {
        Err(CameraError::Unsupported(
            "camera capture requires the web-video feature on web".into(),
        ))
    }
    #[cfg(not(all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(target_feature = "atomics"),
        feature = "web-audio"
    )))]
    {
        Err(CameraError::Unsupported(
            "camera capture isn't supported on this platform yet".into(),
        ))
    }
}

impl Camera {
    /// Whether camera permission querying and device enumeration have a platform backend on this
    /// target and feature set. Headless runs with [`FakeCamera`] work on every target regardless.
    pub const fn supported() -> bool {
        backend::IS_SUPPORTED
    }

    /// Camera access state right now. Never prompts the user.
    ///
    /// Returns the installed thread-local [`FakeCamera`]'s permission when one is active.
    /// Otherwise, in native headless runs before [`crate::video::enable_playback`], returns
    /// [`MediaPermission::Granted`]. On web, returns the last cached state (starting at
    /// [`MediaPermission::Undetermined`]) and triggers a best-effort asynchronous refresh via
    /// `navigator.permissions.query({ name: "camera" })`.
    pub fn permission() -> MediaPermission {
        if let Some(perm) = fake::installed_permission() {
            return perm;
        }
        if use_real_devices() {
            backend::permission()
        } else {
            MediaPermission::Granted
        }
    }

    /// Requests camera access when undecided, then delivers the outcome to `callback` (from any
    /// thread; immediately when already decided or when running headlessly).
    ///
    /// On Apple platforms, checks `NSCameraUsageDescription` in the main bundle's `Info.plist`
    /// before prompting and returns [`MediaPermission::Denied`] if it is missing or blank so the
    /// OS does not abort the process.
    pub fn request_permission(callback: impl FnOnce(MediaPermission) + Send + 'static) {
        if let Some(perm) = fake::request_installed_permission() {
            callback(perm);
            return;
        }
        if use_real_devices() {
            backend::request_permission(Box::new(callback));
        } else {
            callback(MediaPermission::Granted);
        }
    }

    /// Lists available camera devices synchronously.
    ///
    /// Returns the installed thread-local [`FakeCamera`]'s normalized device list when one is
    /// active. Otherwise, returns an empty list in native headless runs before
    /// [`crate::video::enable_playback`] and on unsupported platforms. On web, returns the last
    /// cached device list populated by [`devices_async`](Self::devices_async) (initially empty).
    /// Results are deduplicated, normalized, and sorted with the default camera first.
    pub fn devices() -> Vec<CameraDevice> {
        if let Some(devices) = fake::installed_devices() {
            return devices;
        }
        if use_real_devices() {
            normalize_camera_devices(backend::list_devices())
        } else {
            Vec::new()
        }
    }

    /// Lists available camera devices asynchronously.
    ///
    /// On web (`wasm32-unknown-unknown` without `atomics`, with `web-audio`), queries
    /// `navigator.mediaDevices.enumerateDevices()`, filters `videoinput` entries, updates the
    /// cached list returned by [`devices`](Self::devices), and invokes `callback`. Before camera
    /// permission is granted, browsers omit device IDs and labels, yielding an empty list. On
    /// other platforms (and whenever a [`FakeCamera`] is installed), invokes `callback`
    /// immediately with the result of [`devices`](Self::devices).
    pub fn devices_async(callback: impl FnOnce(Vec<CameraDevice>) + Send + 'static) {
        if let Some(devices) = fake::installed_devices() {
            callback(devices);
            return;
        }
        if !use_real_devices() {
            callback(Vec::new());
            return;
        }
        #[cfg(all(
            target_arch = "wasm32",
            target_os = "unknown",
            not(target_feature = "atomics"),
            feature = "web-audio"
        ))]
        {
            web::list_devices_async(Box::new(callback));
        }
        #[cfg(not(all(
            target_arch = "wasm32",
            target_os = "unknown",
            not(target_feature = "atomics"),
            feature = "web-audio"
        )))]
        {
            callback(normalize_camera_devices(backend::list_devices()));
        }
    }

    /// Starts live camera capture with `config` into a newly allocated [`NativeSurface`].
    ///
    /// On Apple platforms, strictly checks `NSCameraUsageDescription` and requires
    /// [`MediaPermission::Granted`] before configuring `AVCaptureSession` and dispatching
    /// `startRunning` onto a dedicated serial queue. On Windows (`windows-media`), activates the
    /// matching Media Foundation video device and streams from a dedicated MTA `IMFSourceReader`
    /// worker thread. On Linux, captures through runtime-loaded GStreamer 1.0 (`v4l2src`, falling
    /// back to `pipewiresrc` when no device ID is requested and no V4L2 capture node exists) on a
    /// dedicated worker thread. On web, invokes `getUserMedia` synchronously
    /// while returning the handle whose [`surface`](Self::surface) receives frames once resolved.
    /// If asynchronous setup or playback later fails, [`is_stopped`](Self::is_stopped) becomes
    /// `true` and [`last_error`](Self::last_error) holds the cause.
    pub fn start(mut config: CameraConfig) -> Result<Self, CameraError> {
        config.validate()?;
        config.device_id = config.device_id.map(|id| clean_device_string(&id));

        let surface = NativeSurface::new();
        let state = Arc::new(CaptureState::new());

        let active = if let Some(res) = fake::start_installed(&config, &surface, Arc::clone(&state))
        {
            ActiveBackend::Fake(res?)
        } else if !use_real_devices() {
            return Err(CameraError::Unsupported(
                "camera capture is unavailable in headless mode without FakeCamera".into(),
            ));
        } else {
            start_platform(&config, &surface, Arc::clone(&state))?
        };

        Ok(Self {
            inner: Arc::new(CameraInner {
                surface,
                config,
                state,
                backend: Mutex::new(Some(active)),
            }),
        })
    }

    /// The [`NativeSurface`] receiving captured camera frames.
    pub fn surface(&self) -> &NativeSurface {
        &self.inner.surface
    }

    /// The normalized configuration passed to [`start`](Self::start).
    pub fn config(&self) -> &CameraConfig {
        &self.inner.config
    }

    /// Whether this capture session is still starting or actively streaming.
    pub fn is_active(&self) -> bool {
        !self.inner.state.is_stopped()
    }

    /// Whether this capture session has stopped (via [`stop`](Self::stop), platform termination,
    /// or a terminal error).
    pub fn is_stopped(&self) -> bool {
        self.inner.state.is_stopped()
    }

    /// Most recent terminal error reported by the session, if any.
    pub fn last_error(&self) -> Option<CameraError> {
        self.inner.state.last_error()
    }

    /// Stops capture and releases underlying platform handles. Idempotent.
    pub fn stop(&self) {
        self.inner.stop_inner();
    }

    /// On web (`wasm32-unknown-unknown`, without `atomics`, with `web-video`), returns the active
    /// browser `MediaStream` returned by `getUserMedia` for forwarding to WebRTC.
    ///
    /// Returns `None` while waiting for `getUserMedia` to resolve, after capture stops, or when
    /// backed by [`FakeCamera`].
    #[cfg(all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(target_feature = "atomics"),
        feature = "web-video"
    ))]
    pub fn web_media_stream(&self) -> Option<wasm_bindgen::JsValue> {
        let guard = lock(&self.inner.backend);
        match guard.as_ref() {
            Some(ActiveBackend::Web(handle)) => web::media_stream(handle),
            _ => None,
        }
    }
}

/// Normalizes, deduplicates, enforces at most one default, and deterministically sorts raw
/// platform camera descriptors.
pub(super) fn normalize_camera_devices(raw: Vec<CameraDevice>) -> Vec<CameraDevice> {
    // OS device IDs are trusted platform strings: use workspace Fx hashing.
    let mut by_id: HashMap<String, usize> =
        HashMap::with_capacity_and_hasher(raw.len(), Default::default());
    let mut out: Vec<CameraDevice> = Vec::with_capacity(raw.len());

    for item in raw {
        let normalized = CameraDevice::new(item.id, item.name, item.is_default, item.position);
        if normalized.id.is_empty() {
            continue;
        }
        if let Some(&idx) = by_id.get(&normalized.id) {
            if normalized.is_default {
                out[idx].is_default = true;
            }
            if out[idx].name == out[idx].id && normalized.name != normalized.id {
                out[idx].name = normalized.name;
            }
            if out[idx].position == CameraPosition::Unknown
                && normalized.position != CameraPosition::Unknown
            {
                out[idx].position = normalized.position;
            }
        } else {
            let idx = out.len();
            by_id.insert(normalized.id.clone(), idx);
            out.push(normalized);
        }
    }

    // Keep at most one default camera (first encountered wins).
    let mut seen_default = false;
    for dev in &mut out {
        if dev.is_default {
            if seen_default {
                dev.is_default = false;
            } else {
                seen_default = true;
            }
        }
    }

    rune_core::sort::small_sort_unstable_by(&mut out, |a, b| {
        b.is_default
            .cmp(&a.is_default)
            .then_with(|| {
                a.name
                    .bytes()
                    .map(|byte| byte.to_ascii_lowercase())
                    .cmp(b.name.bytes().map(|byte| byte.to_ascii_lowercase()))
            })
            .then_with(|| a.id.cmp(&b.id))
            .is_lt()
    });
    out
}

/// Strips interior NUL bytes and trims leading/trailing whitespace from a platform device string.
pub(super) fn clean_device_string(raw: &str) -> String {
    if !raw.as_bytes().contains(&0) {
        return raw.trim().to_owned();
    }
    let mut cleaned = String::with_capacity(raw.len());
    for part in raw.split('\0') {
        cleaned.push_str(part);
    }
    let trimmed = cleaned.trim();
    if trimmed.len() == cleaned.len() {
        cleaned
    } else {
        trimmed.to_owned()
    }
}
