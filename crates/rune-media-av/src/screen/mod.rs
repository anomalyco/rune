//! Cross-platform display and window capture into [`NativeSurface`], permission queries, source
//! enumeration, lazy thumbnails, and headless [`FakeScreenCapture`] test double.
//!
//! Platforms split cleanly between two picker models reported by [`ScreenCapture::picker_kind`]:
//!
//! - [`ScreenPickerKind::InApp`]: the app lists shareable displays and windows via
//!   [`ScreenSource::list`], fetches optional on-demand previews via [`ScreenSource::thumbnail`],
//!   and starts capture with [`ScreenTarget::Source`].
//! - [`ScreenPickerKind::SystemOwned`]: the browser or OS compositor owns the picker dialog,
//!   [`ScreenSource::list`] returns an empty list, and capture starts with
//!   [`ScreenTarget::SystemPicker`].
//!
//! Current platform backends:
//!
//! - **macOS (`macos-media`):** `CGPreflightScreenCaptureAccess` / `CGRequestScreenCaptureAccess`
//!   (public CoreGraphics symbols resolved via `dlsym`) and runtime-loaded `ScreenCaptureKit`
//!   (`SCShareableContent`, `SCContentFilter` with application-level self-exclusion via
//!   `initWithDisplay:excludingApplications:exceptingWindows:` when no foreign-process windows are
//!   listed in `exclude_window_numbers` and `excludingWindows:` otherwise, `SCStream` delivering
//!   zero-copy `CVPixelBuffer` frames into [`NativeSurface`], and `SCScreenshotManager` thumbnails
//!   on macOS 14+). Requires macOS 12.3+ at runtime; older macOS versions and iOS are never
//!   hard-linked against `ScreenCaptureKit`.
//! - **Web (`wasm32-unknown-unknown`, without `atomics`, `web-video`):**
//!   `navigator.mediaDevices.getDisplayMedia` via `js_sys::Reflect` (no extra `web-sys` features),
//!   publishing frames into [`NativeSurface`] through a detached `<video>` element and exposing
//!   [`ScreenCapture::web_media_stream`] for WebRTC publishing.
//! - **Windows (`windows-media`):** [`ScreenPickerKind::InApp`], `EnumDisplayMonitors` /
//!   `GetMonitorInfoW` / `EnumWindows` enumeration (filtering `DWMWA_CLOAKED` via runtime-loaded
//!   `dwmapi.dll`, tool windows, self, and `exclude_window_numbers`), bounded GDI thumbnails
//!   (`PrintWindow(PW_RENDERFULLCONTENT)` and `BitBlt` / runtime-loaded `StretchBlt`), and
//!   `Windows.Graphics.Capture` (`Direct3D11CaptureFramePool::CreateFreeThreaded`, Windows 10
//!   1903+) streaming BGRA frames into [`NativeSurface`] via `D3d11FrameBridge` (with a staging
//!   BGRA fallback). Because `IGraphicsCaptureItemInterop::CreateForMonitor` does not accept a
//!   window exclusion list, excluding this app's own windows on Windows display capture requires
//!   callers to call `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)` on their own
//!   windows, and passing a non-empty [`ScreenCaptureConfig::exclude_window_numbers`] for a
//!   Windows display target fails closed with [`ScreenCaptureError::Unsupported`].
//! - **Linux:** [`ScreenPickerKind::SystemOwned`], [`MediaPermission::Undetermined`] (granted
//!   per session in the OS picker), empty source list, and `None` thumbnails. Runs
//!   `org.freedesktop.portal.ScreenCast` (`CreateSession` -> `SelectSources` -> `Start` ->
//!   `OpenPipeWireRemote` with `SCM_RIGHTS` FD passing) over `rune-dbus` and streams
//!   runtime-loaded GStreamer 1.0 `pipewiresrc` -> `appsink` frames into [`NativeSurface`] via
//!   zero-copy `memory:DMABuf` (with pooled CPU fallback) on a dedicated background thread.
//!   Because `org.freedesktop.portal.ScreenCast.SelectSources` does not support excluding
//!   individual windows or this app's own windows, [`ScreenCaptureConfig::exclude_self`] is
//!   ignored by the portal and a non-empty [`ScreenCaptureConfig::exclude_window_numbers`] fails
//!   closed with [`ScreenCaptureError::Unsupported`].
//! - **iOS / Android / disabled features:** [`MediaPermission::Restricted`], empty source list,
//!   and [`ScreenCaptureError::Unsupported`].
//!
//! When a [`FakeScreenCapture`] is installed on the current thread (via
//! [`FakeScreenCapture::install`]), it overrides the platform backend until its
//! [`FakeScreenCaptureGuard`] is dropped. Otherwise, native headless runs before
//! [`crate::video::enable_playback`] report [`MediaPermission::Granted`], an empty source list,
//! and [`ScreenCaptureError::Unsupported`] on [`ScreenCapture::start`] without touching host
//! capture APIs.

#![deny(unsafe_code)]

#[cfg(any(all(target_os = "macos", feature = "macos-media"), test))]
#[cfg_attr(
    not(all(target_os = "macos", feature = "macos-media")),
    allow(dead_code)
)]
mod apple;
mod fake;
#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod linux;
#[cfg(test)]
mod linux_tests;
#[cfg(test)]
mod tests;
mod types;
#[cfg(not(any(
    target_os = "linux",
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "windows", feature = "windows-media"),
    all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(target_feature = "atomics"),
        feature = "web-video"
    ),
)))]
mod unsupported;
#[cfg(any(
    all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(target_feature = "atomics"),
        feature = "web-video"
    ),
    test
))]
#[cfg_attr(
    not(all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(target_feature = "atomics"),
        feature = "web-video"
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
#[cfg(test)]
mod windows_tests;

#[cfg(target_os = "linux")]
use self::linux as backend;
#[cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    not(target_feature = "atomics"),
    feature = "web-video"
))]
use self::web as backend;
#[cfg(all(target_os = "windows", feature = "windows-media"))]
use self::windows as backend;
#[cfg(all(target_os = "macos", feature = "macos-media"))]
use apple as backend;
#[cfg(not(any(
    target_os = "linux",
    all(target_os = "macos", feature = "macos-media"),
    all(target_os = "windows", feature = "windows-media"),
    all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(target_feature = "atomics"),
        feature = "web-video"
    ),
)))]
use unsupported as backend;

pub use crate::recorder::MediaPermission;
pub use fake::{FakeScreenCapture, FakeScreenCaptureGuard};
pub use types::{
    ScreenCaptureConfig, ScreenCaptureError, ScreenListOptions, ScreenPickerKind, ScreenSourceInfo,
    ScreenSourceKind, ScreenTarget,
};

use crate::lock::lock;
use crate::native_surface::NativeSurface;
use rune_core::HashMap;
use rune_image::Pixels;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Hard ceiling for thumbnail longest-side dimension in pixels.
pub(super) const MAX_THUMBNAIL_SIDE: u32 = 4096;

pub(super) type PermissionCallback = Box<dyn FnOnce(MediaPermission) + Send>;
pub(super) type ListCallback = Box<dyn FnOnce(Vec<ScreenSourceInfo>) + Send>;
pub(super) type ThumbnailCallback = Box<dyn FnOnce(Option<Pixels>) + Send>;

/// Display and window discovery entry point for screen capture.
#[derive(Clone, Debug)]
pub struct ScreenSource {
    _private: (),
}

/// Whether live platform capture APIs may be called: after [`crate::video::enable_playback`] on
/// native hosts, and always in browser builds.
fn use_real_capture() -> bool {
    cfg!(all(target_arch = "wasm32", target_os = "unknown")) || crate::video::playback_enabled()
}

impl ScreenSource {
    /// Lists shareable displays and windows asynchronously.
    ///
    /// Results are normalized, deduplicated by ID, and sorted with displays before windows, then
    /// case-insensitively by title, owning application name, and ID. When a [`FakeScreenCapture`]
    /// is installed on the current thread, `callback` runs immediately with the filtered fake
    /// list. On [`ScreenPickerKind::SystemOwned`] platforms, in native headless runs before
    /// [`crate::video::enable_playback`], and on unsupported platforms, returns an empty list.
    pub fn list(
        options: ScreenListOptions,
        callback: impl FnOnce(Vec<ScreenSourceInfo>) + Send + 'static,
    ) {
        if let Some(sources) = fake::installed_sources(&options) {
            callback(sources);
            return;
        }
        if !use_real_capture() || (!options.include_displays && !options.include_windows) {
            callback(Vec::new());
            return;
        }
        backend::list(options, Box::new(callback));
    }

    /// Captures a single downscaled RGBA thumbnail for `source_id` (longest side capped at
    /// `max_size.min(4096)` pixels).
    ///
    /// Invokes `callback` with `None` when `source_id` is empty or unknown, when `max_size == 0`,
    /// or when the active backend cannot produce on-demand thumbnails (for example macOS < 14,
    /// web, or unsupported targets).
    pub fn thumbnail(
        source_id: &str,
        max_size: u32,
        callback: impl FnOnce(Option<Pixels>) + Send + 'static,
    ) {
        let cleaned = clean_string(source_id);
        if cleaned.is_empty() || max_size == 0 {
            callback(None);
            return;
        }
        let clamped = max_size.min(MAX_THUMBNAIL_SIDE);
        if let Some(thumb) = fake::installed_thumbnail(&cleaned, clamped) {
            callback(thumb);
            return;
        }
        if !use_real_capture() {
            callback(None);
            return;
        }
        backend::thumbnail(&cleaned, clamped, Box::new(callback));
    }
}

pub(super) struct CaptureState {
    stopped: AtomicBool,
    error: Mutex<Option<ScreenCaptureError>>,
}

impl CaptureState {
    fn new() -> Self {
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

    pub(super) fn fail(&self, err: ScreenCaptureError) {
        {
            let mut slot = lock(&self.error);
            if slot.is_none() {
                *slot = Some(err);
            }
        }
        self.stopped.store(true, Ordering::Release);
    }
}

enum ActiveBackend {
    Fake(#[allow(dead_code)] fake::FakeSessionHandle),
    #[cfg(target_os = "linux")]
    Linux(#[allow(dead_code)] linux::LinuxSession),
    #[cfg(all(target_os = "macos", feature = "macos-media"))]
    Apple(#[allow(dead_code)] apple::AppleSession),
    #[cfg(all(target_os = "windows", feature = "windows-media"))]
    Windows(#[allow(dead_code)] windows::WindowsSession),
    #[cfg(all(
        target_arch = "wasm32",
        target_os = "unknown",
        not(target_feature = "atomics"),
        feature = "web-video"
    ))]
    Web(web::WebSessionHandle),
}

struct CaptureInner {
    surface: NativeSurface,
    target: ScreenTarget,
    config: ScreenCaptureConfig,
    state: Arc<CaptureState>,
    backend: Mutex<Option<ActiveBackend>>,
}

impl CaptureInner {
    fn stop_inner(&self) {
        self.state.mark_stopped();
        let active = lock(&self.backend).take();
        drop(active);
    }
}

impl Drop for CaptureInner {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

/// Active screen or window capture session streaming frames into a [`NativeSurface`].
///
/// Clones share the same underlying session and [`NativeSurface`]. Calling [`stop`](Self::stop)
/// or dropping the last clone stops capture and releases platform resources.
///
/// ```
/// use rune_media_av::{
///     FakeScreenCapture, ScreenCapture, ScreenCaptureConfig, ScreenSourceInfo, ScreenSourceKind,
///     ScreenTarget,
/// };
///
/// let fake = FakeScreenCapture::new().source(ScreenSourceInfo::new(
///     "display:1",
///     ScreenSourceKind::Display,
///     "Main Display",
///     None,
///     [1920, 1080],
/// ));
/// let _guard = fake.install();
/// let capture = ScreenCapture::start(
///     ScreenTarget::source("display:1"),
///     ScreenCaptureConfig::new().fps(60),
/// )
/// .unwrap();
/// assert!(capture.is_active());
/// capture.stop();
/// assert!(!capture.is_active());
/// ```
#[derive(Clone)]
pub struct ScreenCapture {
    inner: Arc<CaptureInner>,
}

impl fmt::Debug for ScreenCapture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScreenCapture")
            .field("target", &self.inner.target)
            .field("config", &self.inner.config)
            .field("active", &self.is_active())
            .field("last_error", &self.last_error())
            .finish()
    }
}

impl ScreenCapture {
    /// Whether this target and feature set includes a live screen-capture backend.
    /// Headless runs using [`FakeScreenCapture`] work on every target regardless.
    pub const fn supported() -> bool {
        backend::IS_SUPPORTED
    }

    /// Whether the active platform supports an in-app picker ([`ScreenPickerKind::InApp`]) or
    /// presents its own OS/browser picker ([`ScreenPickerKind::SystemOwned`]).
    ///
    /// Returns the installed thread-local [`FakeScreenCapture`]'s configured picker kind when
    /// one is active.
    pub fn picker_kind() -> ScreenPickerKind {
        fake::installed_picker_kind().unwrap_or(backend::PICKER_KIND)
    }

    /// Screen-recording access state right now. Never prompts the user.
    ///
    /// On macOS, `CGPreflightScreenCaptureAccess` is boolean, so ungranted access reports
    /// [`MediaPermission::Undetermined`] until [`request_permission`](Self::request_permission)
    /// returns ungranted in the current session, after which it reports
    /// [`MediaPermission::Denied`]. On web, returns [`MediaPermission::Restricted`] if
    /// `navigator.mediaDevices.getDisplayMedia` is unavailable and otherwise returns the last
    /// observed state (starting at [`MediaPermission::Undetermined`]). On Windows, desktop
    /// capture does not require a system consent prompt, so this reports
    /// [`MediaPermission::Granted`]. On Linux, `org.freedesktop.portal.ScreenCast` grants access
    /// per session inside its picker dialog, so this reports [`MediaPermission::Undetermined`].
    pub fn permission() -> MediaPermission {
        if let Some(perm) = fake::installed_permission() {
            return perm;
        }
        if use_real_capture() {
            backend::permission()
        } else {
            MediaPermission::Granted
        }
    }

    /// Requests screen-recording access when undecided and delivers the outcome to `callback`.
    ///
    /// On macOS, calls the public CoreGraphics `CGRequestScreenCaptureAccess` function (which
    /// does not require an `Info.plist` usage-description key and never aborts the process when
    /// absent). On web, browsers combine permission with the picker dialog shown by
    /// [`start`](Self::start), so this returns the current permission state without opening an
    /// extra picker. On Windows, invokes `callback` immediately with
    /// [`MediaPermission::Granted`]. On Linux, the ScreenCast portal ties consent to its
    /// per-session picker, so this invokes `callback` immediately with
    /// [`MediaPermission::Undetermined`].
    pub fn request_permission(callback: impl FnOnce(MediaPermission) + Send + 'static) {
        if let Some(perm) = fake::request_installed_permission() {
            callback(perm);
            return;
        }
        if use_real_capture() {
            backend::request_permission(Box::new(callback));
        } else {
            callback(MediaPermission::Granted);
        }
    }

    /// Starts capturing `target` with `config` into a newly allocated [`NativeSurface`].
    ///
    /// On macOS and web, asynchronous platform setup (`SCShareableContent` / `getDisplayMedia`)
    /// begins immediately while the returned [`ScreenCapture`] already exposes its
    /// [`surface`](Self::surface). On web, call this directly from a user-gesture handler so the
    /// browser allows `getDisplayMedia`. If setup subsequently fails or the user cancels the
    /// picker, [`is_active`](Self::is_active) becomes `false` and [`last_error`](Self::last_error)
    /// holds the cause. On Windows, `exclude_self` for display captures requires callers to call
    /// `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)` on their own windows because
    /// `IGraphicsCaptureItemInterop::CreateForMonitor` does not take an exclusion list, and a
    /// non-empty [`ScreenCaptureConfig::exclude_window_numbers`] on a display target fails closed
    /// with [`ScreenCaptureError::Unsupported`] rather than silently capturing excluded windows.
    /// On Linux, only [`ScreenTarget::SystemPicker`] is supported; the portal handshake and
    /// GStreamer `pipewiresrc` pipeline run on a background worker thread,
    /// [`ScreenCaptureConfig::exclude_self`] is ignored because `SelectSources` exposes no
    /// exclusion option, and a non-empty [`ScreenCaptureConfig::exclude_window_numbers`] fails
    /// closed with [`ScreenCaptureError::Unsupported`].
    pub fn start(
        target: ScreenTarget,
        config: ScreenCaptureConfig,
    ) -> Result<Self, ScreenCaptureError> {
        config.validate()?;
        let target = match target {
            ScreenTarget::Source(id) => {
                let cleaned = clean_string(&id);
                if cleaned.is_empty() {
                    return Err(ScreenCaptureError::InvalidConfig(
                        "screen source id must not be empty".into(),
                    ));
                }
                ScreenTarget::Source(cleaned)
            }
            ScreenTarget::SystemPicker => ScreenTarget::SystemPicker,
        };

        let surface = NativeSurface::new();
        let state = Arc::new(CaptureState::new());

        let active = if let Some(res) =
            fake::start_installed(&target, &config, &surface, Arc::clone(&state))
        {
            ActiveBackend::Fake(res?)
        } else if !use_real_capture() {
            return Err(ScreenCaptureError::Unsupported(
                "screen capture is unavailable in headless mode without FakeScreenCapture".into(),
            ));
        } else {
            backend::start(&target, &config, &surface, Arc::clone(&state))?
        };

        Ok(Self {
            inner: Arc::new(CaptureInner {
                surface,
                target,
                config,
                state,
                backend: Mutex::new(Some(active)),
            }),
        })
    }

    /// The [`NativeSurface`] receiving captured frames.
    pub fn surface(&self) -> &NativeSurface {
        &self.inner.surface
    }

    /// The normalized target passed to [`start`](Self::start).
    pub fn target(&self) -> &ScreenTarget {
        &self.inner.target
    }

    /// The configuration passed to [`start`](Self::start).
    pub fn config(&self) -> &ScreenCaptureConfig {
        &self.inner.config
    }

    /// Whether this capture session is still starting or actively streaming.
    pub fn is_active(&self) -> bool {
        !self.inner.state.is_stopped()
    }

    /// Most recent terminal error reported by the session (for example picker cancellation or an
    /// OS-initiated stop), if any.
    pub fn last_error(&self) -> Option<ScreenCaptureError> {
        lock(&self.inner.state.error).clone()
    }

    /// Stops capture and releases underlying platform handles. Idempotent.
    pub fn stop(&self) {
        self.inner.stop_inner();
    }

    /// On web (`wasm32-unknown-unknown`, without `atomics`, with `web-video`), returns the active
    /// browser `MediaStream` returned by `getDisplayMedia` for forwarding to WebRTC.
    ///
    /// Returns `None` while waiting for the user to finish picking a source, after capture stops,
    /// or when backed by [`FakeScreenCapture`].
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

/// Normalizes, filters, deduplicates by ID, and deterministically sorts raw source descriptors.
pub(super) fn normalize_sources(
    raw: Vec<ScreenSourceInfo>,
    options: Option<&ScreenListOptions>,
) -> Vec<ScreenSourceInfo> {
    let mut by_id: HashMap<String, usize> =
        HashMap::with_capacity_and_hasher(raw.len(), Default::default());
    let mut out: Vec<ScreenSourceInfo> = Vec::with_capacity(raw.len());

    for item in raw {
        let window_number = item.window_number;
        let mut normalized =
            ScreenSourceInfo::new(item.id, item.kind, item.title, item.app_name, item.size_px);
        normalized.window_number = window_number;
        if normalized.id.is_empty() {
            continue;
        }
        if let Some(opts) = options {
            match normalized.kind {
                ScreenSourceKind::Display if !opts.include_displays => continue,
                ScreenSourceKind::Window if !opts.include_windows => continue,
                ScreenSourceKind::Window => {
                    if let Some(num) = normalized.window_number
                        && opts.exclude_window_numbers.contains(&num)
                    {
                        continue;
                    }
                }
                ScreenSourceKind::Display => {}
            }
        }
        if let Some(&idx) = by_id.get(&normalized.id) {
            if out[idx].title == out[idx].id && normalized.title != normalized.id {
                out[idx].title = normalized.title;
            }
            if out[idx].app_name.is_none() && normalized.app_name.is_some() {
                out[idx].app_name = normalized.app_name;
            }
            if out[idx].size_px == [0, 0] && normalized.size_px != [0, 0] {
                out[idx].size_px = normalized.size_px;
            }
            if out[idx].window_number.is_none() && normalized.window_number.is_some() {
                out[idx].window_number = normalized.window_number;
            }
        } else {
            let idx = out.len();
            by_id.insert(normalized.id.clone(), idx);
            out.push(normalized);
        }
    }

    rune_core::sort::small_sort_unstable_by(&mut out, |a, b| {
        let kind_rank = |k: ScreenSourceKind| match k {
            ScreenSourceKind::Display => 0u8,
            ScreenSourceKind::Window => 1u8,
        };
        kind_rank(a.kind)
            .cmp(&kind_rank(b.kind))
            .then_with(|| cmp_ascii_ci(&a.title, &b.title))
            .then_with(|| {
                cmp_ascii_ci(
                    a.app_name.as_deref().unwrap_or(""),
                    b.app_name.as_deref().unwrap_or(""),
                )
            })
            .then_with(|| a.id.cmp(&b.id))
            .is_lt()
    });
    out
}

fn cmp_ascii_ci(a: &str, b: &str) -> std::cmp::Ordering {
    a.bytes()
        .map(|byte| byte.to_ascii_lowercase())
        .cmp(b.bytes().map(|byte| byte.to_ascii_lowercase()))
}

/// Computes downscaled dimensions fitting inside `max_size` while preserving aspect ratio.
pub(super) fn fit_thumbnail_size(width: u32, height: u32, max_size: u32) -> [u32; 2] {
    let cap = max_size.clamp(1, MAX_THUMBNAIL_SIDE);
    if width == 0 || height == 0 {
        return [cap, cap];
    }
    let longest = width.max(height);
    if longest <= cap {
        return [width, height];
    }
    let scale = f64::from(cap) / f64::from(longest);
    let tw = ((f64::from(width) * scale).round() as u32).clamp(1, cap);
    let th = ((f64::from(height) * scale).round() as u32).clamp(1, cap);
    [tw, th]
}

/// Strips interior NUL bytes and trims leading/trailing whitespace from a platform string.
pub(super) fn clean_string(raw: &str) -> String {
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
