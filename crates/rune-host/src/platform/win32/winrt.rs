//! Process-lifetime anchoring for Windows Runtime (`UISettings` and `CompositionCapabilities`)
//! activation.
//!
//! Launching a packaged (Microsoft Store) app via an App Execution Alias (for example `pwsh.exe`
//! from `std::process::Command::spawn`) resolves the alias in-process inside `CreateProcessW` and
//! leaves Windows 11 COM reporting `APTTYPE_MTA` / `APTTYPEQUALIFIER_IMPLICIT_MTA` without a
//! caller-owned `CoIncrementMTAUsage` cookie. `windows-core`'s factory loader only calls
//! `CoIncrementMTAUsage` when `RoGetActivationFactory` returns `CO_E_NOTINITIALIZED`, so it skips
//! acquiring a permanent cookie in that state. Any subsequent balanced `CoInitializeEx` /
//! `CoUninitialize` (MTA or STA) then drops the process COM initialization back to
//! `CO_E_NOTINITIALIZED` and unloads `twinapi.appcore.dll` and `Windows.UI.dll` while static
//! `OnceLock<UISettings>` instances, `windows-core` factory caches, or in-flight calls (such as
//! `CoreApplicationFactory::get_PrivateProperties`) are still live — causing `0xc0000005` access
//! violations in unloaded `twinapi.appcore.dll`.
//!
//! Even with `CoIncrementMTAUsage` held, `CoreApplicationFactory` (`twinapi.appcore.dll`) is
//! queried transiently inside `Windows.UI.dll` and returns `DllCanUnloadNow() == S_OK` once that
//! reference drops, so `CoFreeUnusedLibrariesEx` can still unload `twinapi.appcore.dll`.
//!
//! `ensure_anchored` runs lazily once before the first WinRT activation in Rune:
//! 1. Unconditionally calls `CoIncrementMTAUsage` and leaks the cookie for process lifetime
//!    (leaving the calling thread's own apartment unchanged so the UI thread still enters STA via
//!    `OleInitialize` with `S_OK`).
//! 2. Loads [`WINRT_PINNED_DLLS`] exclusively from `System32` (`LOAD_LIBRARY_SEARCH_SYSTEM32` via
//!    `load_system_dll`) and pins each loaded handle with
//!    `GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_PIN | GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS)`
//!    so neither `CoUninitialize`, `CoFreeUnusedLibrariesEx`, nor an external `FreeLibrary` can
//!    unload them before process exit.

use std::sync::OnceLock;

/// System32 DLLs backing WinRT `UISettings` activation and its internal `CoreApplication` lookup.
///
/// Both are pinned permanently once Rune actually activates WinRT so headless runs and callers
/// that never touch WinRT incur zero extra DLL loads.
#[doc(hidden)] pub const WINRT_PINNED_DLLS: [&str; 2] = ["twinapi.appcore.dll", "Windows.UI.dll"];

/// Result of calling `CoIncrementMTAUsage` unconditionally once for the process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum MtaAnchorState {
    /// `CoIncrementMTAUsage` returned `S_OK` and its opaque `CO_MTA_USAGE_COOKIE` raw pointer is
    /// retained for the lifetime of the process (never passed to `CoDecrementMTAUsage`).
    Anchored {
        #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
        cookie: usize,
    },
    /// `CoIncrementMTAUsage` returned an error `HRESULT`.
    Failed,
}

/// Result of loading and pinning one System32 DLL for the process lifetime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ModulePinState {
    /// Loaded from `System32` and permanently pinned via `GET_MODULE_HANDLE_EX_FLAG_PIN`.
    Pinned,
    /// Loaded from `System32` and retained in the process-wide DLL cache, though
    /// `GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_PIN)` declined (for example under a shim).
    HeldUnpinned,
    /// Not present in `System32` (for example on stripped server SKUs or Wine).
    Missing,
}

/// Recorded outcome of one-time process-wide WinRT anchoring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct AnchorReport {
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub mta: MtaAnchorState,
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub pins: [(&'static str, ModulePinState); WINRT_PINNED_DLLS.len()],
}

#[cfg(any(test, feature = "test-hooks"))]
impl AnchorReport {
    #[doc(hidden)] pub fn is_mta_anchored(&self) -> bool {
        matches!(self.mta, MtaAnchorState::Anchored { .. })
    }

    #[doc(hidden)] pub fn pin_state(&self, name: &str) -> Option<ModulePinState> {
        self.pins
            .iter()
            .find(|(dll, _)| dll.eq_ignore_ascii_case(name))
            .map(|(_, state)| *state)
    }

    #[doc(hidden)] pub fn is_pinned(&self, name: &str) -> bool {
        self.pin_state(name) == Some(ModulePinState::Pinned)
    }
}

/// Narrow OS seam so anchoring order, partial-failure resilience, and exact-once initialization
/// can be verified deterministically on every host OS.
#[doc(hidden)] pub trait WinRtAnchorSeam {
    /// Unconditionally increments process MTA usage, returning the opaque cookie value on `S_OK`.
    fn increment_mta_usage(&mut self) -> Option<usize>;
    /// Loads `name` strictly from `System32` and keeps one cached process-lifetime reference.
    /// Callers must never pass the returned handle to `FreeLibrary`.
    fn load_system_dll(&mut self, name: &str) -> Option<usize>;
    /// Pins an already-loaded `HMODULE` permanently via
    /// `GET_MODULE_HANDLE_EX_FLAG_PIN | GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS`.
    fn pin_module(&mut self, handle: usize) -> bool;
}

/// Anchors the implicit process MTA first, then loads and pins every DLL in [`WINRT_PINNED_DLLS`].
///
/// Failures are non-fatal and independent: a failed `CoIncrementMTAUsage` still pins the DLLs, and
/// a missing or unpinnable DLL never blocks pinning its siblings.
#[doc(hidden)] pub fn anchor_with<S: WinRtAnchorSeam>(seam: &mut S) -> AnchorReport {
    let mta = match seam.increment_mta_usage() {
        Some(cookie) => MtaAnchorState::Anchored { cookie },
        None => MtaAnchorState::Failed,
    };
    let pins = WINRT_PINNED_DLLS.map(|name| {
        let state = match seam.load_system_dll(name) {
            Some(handle) if handle != 0 => {
                if seam.pin_module(handle) {
                    ModulePinState::Pinned
                } else {
                    ModulePinState::HeldUnpinned
                }
            }
            _ => ModulePinState::Missing,
        };
        (name, state)
    });
    AnchorReport { mta, pins }
}

/// Process-wide (or test-local) once-initialized WinRT anchor latch.
#[doc(hidden)] pub struct WinRtAnchorSlot {
    #[doc(hidden)] pub report: OnceLock<AnchorReport>,
}

impl WinRtAnchorSlot {
    #[doc(hidden)] pub const fn new() -> Self {
        Self { report: OnceLock::new() }
    }

    /// Initializes the anchor exactly once via `make_seam`, blocking racing threads until the
    /// first initializer finishes so no caller activates WinRT before anchoring completes.
    #[doc(hidden)] pub fn ensure_with<S: WinRtAnchorSeam>(&self, make_seam: impl FnOnce() -> S) -> AnchorReport {
        *self.report.get_or_init(|| {
            let mut seam = make_seam();
            anchor_with(&mut seam)
        })
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use rune_core::com::HResult;
    use rune_win32::Win32::Foundation::HMODULE;
    use rune_win32::Win32::System::Com::{CO_MTA_USAGE_COOKIE, CoIncrementMTAUsage};
    use rune_win32::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN, GetModuleHandleExW,
    };

    use super::{AnchorReport, WinRtAnchorSeam, WinRtAnchorSlot};

    static ANCHOR: WinRtAnchorSlot = WinRtAnchorSlot::new();

    struct RealWinRtAnchorSeam;

    impl WinRtAnchorSeam for RealWinRtAnchorSeam {
        #[allow(unsafe_code)]
        fn increment_mta_usage(&mut self) -> Option<usize> {
            let mut cookie: CO_MTA_USAGE_COOKIE = std::ptr::null_mut();
            // SAFETY: `CoIncrementMTAUsage` is thread-safe, leaves the calling thread's own COM
            // apartment untouched, and returns an opaque cookie intentionally leaked for the
            // lifetime of the process so COM never tears down the process MTA prematurely.
            HResult(unsafe { CoIncrementMTAUsage(&raw mut cookie) })
                .is_ok()
                .then_some(cookie as usize)
        }

        fn load_system_dll(&mut self, name: &str) -> Option<usize> {
            let handle = super::super::load_system_dll(name);
            (!handle.is_null()).then_some(handle as usize)
        }

        #[allow(unsafe_code)]
        fn pin_module(&mut self, handle: usize) -> bool {
            let mut pinned: HMODULE = std::ptr::null_mut();
            // SAFETY: `handle` is a live `HMODULE` returned by `load_system_dll` and cached for
            // the process lifetime; with `GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS`, `lpModuleName`
            // accepts an address inside that module. `GET_MODULE_HANDLE_EX_FLAG_PIN` permanently
            // pins it until process termination, and `pinned` is a valid aligned out-pointer.
            let ok = unsafe {
                GetModuleHandleExW(
                    GET_MODULE_HANDLE_EX_FLAG_PIN | GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                    handle as *const u16,
                    &raw mut pinned,
                )
            };
            ok != 0 && !pinned.is_null()
        }
    }

    #[doc(hidden)] pub fn anchor_report() -> AnchorReport {
        ANCHOR.ensure_with(|| RealWinRtAnchorSeam)
    }
}

/// Ensures the process-wide WinRT MTA cookie and [`WINRT_PINNED_DLLS`] pins are installed once
/// before calling a WinRT activation API.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn ensure_anchored() {
    let _report = imp::anchor_report();
}

/// Returns the cached [`AnchorReport`], initializing the process-wide WinRT anchor if needed.
#[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
#[doc(hidden)] pub fn anchor_report() -> AnchorReport {
    imp::anchor_report()
}

/// Anchors WinRT process lifetime via [`ensure_anchored`] and constructs a
/// `Windows.UI.ViewManagement.UISettings` instance.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn new_ui_settings() -> rune_core::com::ComResult<super::win_com::ui_settings::UISettings> {
    ensure_anchored();
    super::win_com::ui_settings::UISettings::new()
}

/// Process-wide shared `Windows.UI.ViewManagement.UISettings` proxy kept alive for the lifetime
/// of the process so accent, scroll-bar, and text-scale subscriptions share one COM proxy.
/// Populated only on `Ok(settings)` so a transient activation failure can retry later.
#[cfg(target_os = "windows")]
static SHARED_UI_SETTINGS: OnceLock<super::win_com::ui_settings::UISettings> = OnceLock::new();

#[cfg(target_os = "windows")]
static UI_SETTINGS_WATCH_STARTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Returns the shared `Windows.UI.ViewManagement.UISettings` proxy, anchoring WinRT and
/// activating it once on first successful call (retrying cleanly after transient failures).
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn shared_ui_settings() -> Option<&'static super::win_com::ui_settings::UISettings> {
    if let Some(settings) = SHARED_UI_SETTINGS.get() {
        return Some(settings);
    }
    let settings = new_ui_settings().ok()?;
    SHARED_UI_SETTINGS.set(settings).ok();
    SHARED_UI_SETTINGS.get()
}

/// Returns the shared `UISettings` proxy only if already initialized, avoiding synchronous WinRT
/// activation on the UI thread during cold launch.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn shared_ui_settings_if_ready() -> Option<&'static super::win_com::ui_settings::UISettings> {
    SHARED_UI_SETTINGS.get()
}

/// Starts the single process-wide background WinRT `UISettings` subscription on the shared task
/// pool, attaching `ColorValuesChanged`, `AutoHideScrollBarsChanged`, and
/// `TextScaleFactorChanged` to [`shared_ui_settings`].
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn ensure_ui_settings_watch() {
    use std::sync::atomic::Ordering;

    if UI_SETTINGS_WATCH_STARTED.load(Ordering::Acquire)
        || UI_SETTINGS_WATCH_STARTED.swap(true, Ordering::AcqRel)
    {
        return;
    }
    if rune_core::task::spawn("rune-ui-settings", || {
        let Some(settings) = shared_ui_settings() else {
            UI_SETTINGS_WATCH_STARTED.store(false, Ordering::Release);
            return;
        };
        crate::platform::accent::attach_ui_settings(settings);
        crate::platform::scroll_bars::attach_windows_ui_settings(settings);
        crate::platform::text_scale::attach_windows_ui_settings(settings);
    })
    .is_err()
    {
        UI_SETTINGS_WATCH_STARTED.store(false, Ordering::Release);
    }
}
