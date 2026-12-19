//! Cross-platform camera permission queries, device enumeration, and headless [`FakeCamera`] test
//! double.
//!
//! Live frame capture into [`NativeSurface`](crate::NativeSurface) is not included in this module
//! yet; [`Camera`] exposes permission inspection/requesting and device discovery across platforms:
//!
//! - **Apple (`macos-media` / `ios-media`):** `AVCaptureDevice` (`AVMediaTypeVideo`) and
//!   `AVCaptureDeviceDiscoverySession` via `rune-objc`, checking `NSCameraUsageDescription` in the
//!   bundle's `Info.plist` before prompting so missing keys return [`MediaPermission::Denied`]
//!   instead of terminating the process.
//! - **Windows (`windows-media`):** Media Foundation `MFEnumDeviceSources`
//!   (`MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID`) loaded dynamically from System32
//!   (`mfplat.dll` / `mf.dll`).
//! - **Linux:** `/sys/class/video4linux/video*` enumeration verified via V4L2 `VIDIOC_QUERYCAP`
//!   (`V4L2_CAP_VIDEO_CAPTURE`), skipping metadata-only nodes such as `/dev/video1`.
//! - **Web (`wasm32-unknown-unknown`, without `atomics`, `web-audio`):**
//!   `navigator.mediaDevices.enumerateDevices()` filtered to `videoinput`, cached permission reads
//!   refreshed via `navigator.permissions.query({ name: "camera" })`, and `getUserMedia({ video })`
//!   prompting (immediately stopping tracks) for [`Camera::request_permission`].
//! - **Other targets / disabled features:** [`MediaPermission::Restricted`] and an empty list.
//!
//! When a [`FakeCamera`] is installed on the current thread (via [`FakeCamera::install`]), it
//! always overrides the platform backend until its [`FakeCameraGuard`] is dropped. Otherwise,
//! native headless runs before [`crate::video::enable_playback`] report
//! [`MediaPermission::Granted`] and an empty device list without touching host hardware (matching
//! [`Recorder`](crate::Recorder)).

#![forbid(unsafe_code)]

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
mod tests;
#[cfg(not(any(
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "ios", feature = "ios-media"),
    all(target_os = "windows", feature = "windows-media"),
    target_os = "linux",
    all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-audio"),
)))]
mod unsupported;
#[cfg(any(
    all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-audio"),
    test
))]
#[cfg_attr(
    not(all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-audio")),
    allow(dead_code)
)]
mod web;
#[cfg(all(target_os = "windows", feature = "windows-media"))]
mod windows;

#[cfg(any(
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "ios", feature = "ios-media")
))]
use apple as backend;
#[cfg(target_os = "linux")]
use self::linux as backend;
#[cfg(not(any(
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "ios", feature = "ios-media"),
    all(target_os = "windows", feature = "windows-media"),
    target_os = "linux",
    all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-audio"),
)))]
use unsupported as backend;
#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-audio"))]
use self::web as backend;
#[cfg(all(target_os = "windows", feature = "windows-media"))]
use self::windows as backend;

pub use crate::recorder::MediaPermission;
pub use fake::{FakeCamera, FakeCameraGuard};

use rune_core::HashMap;

/// Physical mounting position of a camera relative to the host device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CameraPosition {
    /// Faces the user (for example, a built-in laptop webcam or phone front camera).
    Front,
    /// Faces away from the user (for example, a phone or tablet rear camera).
    Back,
    /// Externally connected camera (for example, USB or continuity camera).
    External,
    /// Mounting position is unspecified or not reported by the platform.
    #[default]
    Unknown,
}

/// Description of an available video capture (camera) device.
///
/// ```
/// use rune_media_av::{CameraDevice, CameraPosition};
///
/// let cam = CameraDevice::new("cam-0", "Built-in Camera", true, CameraPosition::Front);
/// assert_eq!(cam.id(), "cam-0");
/// assert_eq!(cam.name(), "Built-in Camera");
/// assert!(cam.is_default());
/// assert_eq!(cam.position(), CameraPosition::Front);
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct CameraDevice {
    /// Stable platform device identifier.
    pub id: String,
    /// Human-readable display name shown in device pickers.
    pub name: String,
    /// Whether this device is currently the default camera.
    pub is_default: bool,
    /// Physical mounting position of the camera, when reported by the platform.
    pub position: CameraPosition,
}

impl CameraDevice {
    /// Constructs a normalized [`CameraDevice`] descriptor.
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        is_default: bool,
        position: CameraPosition,
    ) -> Self {
        let id = clean_device_string(&id.into());
        let cleaned_name = clean_device_string(&name.into());
        let name = if cleaned_name.is_empty() {
            id.clone()
        } else {
            cleaned_name
        };
        Self {
            id,
            name,
            is_default,
            position,
        }
    }

    /// Stable platform device identifier.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Human-readable device display name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether this device is currently the default camera.
    pub fn is_default(&self) -> bool {
        self.is_default
    }

    /// Physical mounting position of the camera.
    pub fn position(&self) -> CameraPosition {
        self.position
    }
}

/// Camera permission queries and device discovery entry point.
#[derive(Clone, Debug)]
pub struct Camera {
    _private: (),
}

/// Whether camera queries use the live platform backend: after [`crate::video::enable_playback`]
/// on native hosts, and always in browser builds (which have no headless runtime mode).
fn use_real_devices() -> bool {
    cfg!(all(target_arch = "wasm32", target_os = "unknown")) || crate::video::playback_enabled()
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
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-audio"))]
        {
            web::list_devices_async(Box::new(callback));
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(target_feature = "atomics"), feature = "web-audio")))]
        {
            callback(normalize_camera_devices(backend::list_devices()));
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
