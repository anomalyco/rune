//! System wall-clock and time-zone change notifications ([`ClockChangeKind`]), wall-clock timestamp
//! conversion helpers, and the zero-polling cross-platform watcher driving
//! [`App::on_clock_change`](crate::App::on_clock_change), [`Cx::clock_generation`](crate::Cx::clock_generation),
//! and wall-clock deadline re-evaluation.

#[cfg(target_os = "linux")]
#[doc(hidden)] pub mod linux;
#[cfg(target_os = "macos")]
#[doc(hidden)] pub mod macos;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub mod win32;

#[doc(hidden)] pub use rune_core::clock_conv::{NS_PER_SEC, system_time_to_unix_ns, unix_ns_to_system_time};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use rune_core::clock_conv::{unix_ms_to_unix_ns, unix_ns_to_unix_ms};

pub use rune_core::runtime_pods::clock::ClockChangeKind;

#[doc(hidden)] pub use crate::runtime::api::OnClockChange;

/// Shared emitter handed to desktop platform clock watchers so notifications from OS callbacks or
/// worker threads wake the event loop with [`WakeEvent::ClockChange`](crate::window::WakeEvent::ClockChange).
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(
    not(any(target_os = "macos", target_os = "windows", target_os = "linux")),
    allow(dead_code)
)]
#[doc(hidden)] pub type ClockEmit = std::sync::Arc<dyn Fn(ClockChangeKind) + Send + Sync>;

/// Foundation `NSSystemTimeZoneDidChangeNotification` (macOS & iOS).
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos", target_os = "ios")), allow(dead_code))]
#[doc(hidden)] pub const APPLE_TIME_ZONE_DID_CHANGE: &str = "NSSystemTimeZoneDidChangeNotification";
/// Foundation `NSSystemClockDidChangeNotification` (macOS & iOS).
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos", target_os = "ios")), allow(dead_code))]
#[doc(hidden)] pub const APPLE_SYSTEM_CLOCK_DID_CHANGE: &str = "NSSystemClockDidChangeNotification";
/// AppKit `NSWorkspaceDidWakeNotification` (macOS).
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "macos")), allow(dead_code))]
#[doc(hidden)] pub const MAC_WORKSPACE_DID_WAKE: &str = "NSWorkspaceDidWakeNotification";
/// UIKit `UIApplicationSignificantTimeChangeNotification` (iOS).
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "ios")), allow(dead_code))]
#[doc(hidden)] pub const IOS_SIGNIFICANT_TIME_CHANGE: &str = "UIApplicationSignificantTimeChangeNotification";

/// Pure mapper translating a macOS / iOS notification name into a [`ClockChangeKind`].
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn map_apple_clock_notification(name: &str) -> Option<ClockChangeKind> {
    match name {
        APPLE_TIME_ZONE_DID_CHANGE => Some(ClockChangeKind::TimeZoneChanged),
        APPLE_SYSTEM_CLOCK_DID_CHANGE => Some(ClockChangeKind::SystemClockAdjusted),
        MAC_WORKSPACE_DID_WAKE | IOS_SIGNIFICANT_TIME_CHANGE => {
            Some(ClockChangeKind::SignificantTimeChange)
        }
        _ => None,
    }
}

/// Win32 `WM_TIMECHANGE`.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
#[doc(hidden)] pub const WIN_WM_TIMECHANGE: u32 = 0x001E;
/// Win32 `WM_SETTINGCHANGE` (`WM_WININICHANGE`).
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
#[doc(hidden)] pub const WIN_WM_SETTINGCHANGE: u32 = 0x001A;
/// Win32 `WM_POWERBROADCAST`.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
#[doc(hidden)] pub const WIN_WM_POWERBROADCAST: u32 = 0x0218;
/// Win32 `PBT_APMRESUMEAUTOMATIC` (`WM_POWERBROADCAST` `wParam`).
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
#[doc(hidden)] pub const WIN_PBT_APMRESUMEAUTOMATIC: usize = 0x0012;

/// Pure mapper translating a Win32 clock/timezone/power message into a [`ClockChangeKind`].
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
#[doc(hidden)] pub fn map_win_clock_message(
    message: u32,
    wparam: usize,
    setting_area: Option<&str>,
    tz_changed: bool,
) -> Option<ClockChangeKind> {
    match message {
        WIN_WM_TIMECHANGE => Some(if tz_changed {
            ClockChangeKind::TimeZoneChanged
        } else {
            ClockChangeKind::SystemClockAdjusted
        }),
        WIN_WM_SETTINGCHANGE => {
            let is_tz_area = setting_area.is_some_and(|area| {
                area.eq_ignore_ascii_case("TimeZone") || area.eq_ignore_ascii_case("intl")
            });
            (tz_changed || is_tz_area).then_some(ClockChangeKind::TimeZoneChanged)
        }
        WIN_WM_POWERBROADCAST if wparam == WIN_PBT_APMRESUMEAUTOMATIC => {
            Some(ClockChangeKind::SignificantTimeChange)
        }
        _ => None,
    }
}

/// Pure classifier for Linux `timerfd` (`ECANCELED`) and `/etc/localtime` / `TZ` change wakes.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "linux")), allow(dead_code))]
#[doc(hidden)] pub fn classify_linux_clock_wake(
    tz_changed: bool,
    timer_canceled: bool,
) -> Option<ClockChangeKind> {
    if tz_changed {
        Some(ClockChangeKind::TimeZoneChanged)
    } else if timer_canceled {
        Some(ClockChangeKind::SystemClockAdjusted)
    } else {
        None
    }
}

/// JNI code sent by Android `RuneView` for `Intent.ACTION_TIMEZONE_CHANGED`.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "android")), allow(dead_code))]
#[doc(hidden)] pub const ANDROID_CLOCK_TIME_ZONE: i32 = 0;
/// JNI code sent by Android `RuneView` for `Intent.ACTION_TIME_CHANGED`.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "android")), allow(dead_code))]
#[doc(hidden)] pub const ANDROID_CLOCK_SYSTEM_CLOCK: i32 = 1;
/// JNI code sent by Android `RuneView` for `Intent.ACTION_DATE_CHANGED`.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "android")), allow(dead_code))]
#[doc(hidden)] pub const ANDROID_CLOCK_SIGNIFICANT_TIME: i32 = 2;

/// Decodes an Android `RuneView.nativeClockChanged(kind)` code into a [`ClockChangeKind`].
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "android")), allow(dead_code))]
#[doc(hidden)] pub const fn decode_android_clock_change(code: i32) -> Option<ClockChangeKind> {
    match code {
        ANDROID_CLOCK_TIME_ZONE => Some(ClockChangeKind::TimeZoneChanged),
        ANDROID_CLOCK_SYSTEM_CLOCK => Some(ClockChangeKind::SystemClockAdjusted),
        ANDROID_CLOCK_SIGNIFICANT_TIME => Some(ClockChangeKind::SignificantTimeChange),
        _ => None,
    }
}

/// Coarse drift threshold (milliseconds) for browser foreground-resume wall-clock detection.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const WEB_CLOCK_DRIFT_THRESHOLD_MS: f64 = 2_000.0;

/// Pure classifier for browser `visibilitychange` resume drift between `Date.now()` and
/// `performance.now()` plus `Date.getTimezoneOffset()` changes.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn classify_web_clock_drift(
    wall_delta_ms: f64,
    mono_delta_ms: f64,
    tz_changed: bool,
) -> Option<ClockChangeKind> {
    if tz_changed {
        return Some(ClockChangeKind::TimeZoneChanged);
    }
    if !wall_delta_ms.is_finite() || !mono_delta_ms.is_finite() {
        return None;
    }
    let drift = (wall_delta_ms - mono_delta_ms).abs();
    if drift < WEB_CLOCK_DRIFT_THRESHOLD_MS {
        return None;
    }
    if wall_delta_ms < 0.0 {
        Some(ClockChangeKind::SystemClockAdjusted)
    } else {
        Some(ClockChangeKind::SignificantTimeChange)
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Default)]
#[allow(dead_code)] // Variants hold RAII platform watchers for their Drop impls.
#[doc(hidden)] pub enum PlatformClockWatch {
    #[default]
    None,
    #[cfg(target_os = "macos")]
    MacOS(macos::MacClockWatch),
    #[cfg(target_os = "windows")]
    Win32(win32::Win32ClockWatch),
    #[cfg(target_os = "linux")]
    Linux(linux::LinuxClockWatch),
}

/// Desktop event-loop subsystem owning the zero-polling OS wall-clock and time-zone watcher.
///
/// Starts lazily when at least one live host registers
/// [`App::on_clock_change`](crate::App::on_clock_change), commits a view that reads
/// [`Cx::clock_generation`](crate::Cx::clock_generation), or arms a wall-clock wake, and tears down
/// cleanly when no live host watches clock changes or when the event loop exits.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Default)]
#[doc(hidden)] pub struct ClockWatch {
    #[doc(hidden)] pub started: bool,
    #[doc(hidden)] pub platform: PlatformClockWatch,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl ClockWatch {
    /// Starts the platform clock and time-zone watcher once any live host wants clock changes, or
    /// tears it down if no live host remains that listens for clock changes.
    #[doc(hidden)] pub fn sync(
        &mut self,
        hosts: &mut [Option<Box<dyn crate::window::AnyHost>>],
        proxy: &winit::event_loop::EventLoopProxy<crate::window::WakeEvent>,
    ) {
        self.sync_with(hosts, |this| this.start_platform(proxy));
    }

    #[doc(hidden)] pub fn sync_with(
        &mut self,
        hosts: &mut [Option<Box<dyn crate::window::AnyHost>>],
        start: impl FnOnce(&mut Self) -> bool,
    ) {
        let needed = hosts
            .iter()
            .flatten()
            .any(|h| !h.finished() && h.wants_clock_watch());
        if !needed {
            self.shutdown();
            for host in hosts.iter_mut().flatten() {
                if !host.finished() {
                    host.invalidate_dormant_clock_memos();
                }
            }
            return;
        }
        if self.started {
            return;
        }
        self.started = start(self);
    }

    #[cfg_attr(
        not(any(target_os = "macos", target_os = "windows", target_os = "linux")),
        allow(unused_variables)
    )]
    fn start_platform(
        &mut self,
        proxy: &winit::event_loop::EventLoopProxy<crate::window::WakeEvent>,
    ) -> bool {
        #[cfg(target_os = "macos")]
        {
            let wake_proxy = proxy.clone();
            let emit: ClockEmit = std::sync::Arc::new(move |kind| {
                drop(wake_proxy.send_event(crate::window::WakeEvent::ClockChange(kind)));
            });
            if let Some(watch) = macos::MacClockWatch::new(emit) {
                self.platform = PlatformClockWatch::MacOS(watch);
            }
        }
        #[cfg(target_os = "windows")]
        {
            let wake_proxy = proxy.clone();
            let emit: ClockEmit = std::sync::Arc::new(move |kind| {
                drop(wake_proxy.send_event(crate::window::WakeEvent::ClockChange(kind)));
            });
            if let Some(watch) = win32::Win32ClockWatch::new(emit) {
                self.platform = PlatformClockWatch::Win32(watch);
            }
        }
        #[cfg(target_os = "linux")]
        {
            let wake_proxy = proxy.clone();
            let emit: ClockEmit = std::sync::Arc::new(move |kind| {
                drop(wake_proxy.send_event(crate::window::WakeEvent::ClockChange(kind)));
            });
            if let Some(watch) = linux::LinuxClockWatch::new(emit) {
                self.platform = PlatformClockWatch::Linux(watch);
            }
        }
        !matches!(self.platform, PlatformClockWatch::None)
    }

    /// Unregisters and tears down the platform clock watcher before the event loop closes.
    #[doc(hidden)] pub fn shutdown(&mut self) {
        self.platform = PlatformClockWatch::None;
        self.started = false;
    }
}
