//! System power, screen-lock, and user-session lifecycle events (`PowerEvent`) and the
//! cross-platform watcher backing [`App::on_power`](crate::App::on_power).

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[path = "power/linux.rs"]
mod linux;
#[cfg(target_os = "macos")]
#[path = "power/macos.rs"]
mod macos;
#[cfg(target_os = "windows")]
#[path = "power/win32.rs"]
mod win32;

/// System power, screen-lock, and user-session transitions delivered to
/// [`App::on_power`](crate::App::on_power) and [`WindowSpec::on_power`](crate::WindowSpec::on_power).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PowerEvent {
    /// The machine is about to enter sleep or suspend.
    WillSleep,
    /// The machine resumed from sleep or suspend.
    ///
    /// `user` is `true` when the wake is interactive (displays awake or user-initiated resume),
    /// and `false` for an automatic background ("dark") wake such as macOS Power Nap before
    /// displays wake or Windows `PBT_APMRESUMEAUTOMATIC` without user presence.
    DidWake { user: bool },
    /// The user's screen or session was locked.
    ScreenLocked,
    /// The user's screen or session was unlocked.
    ScreenUnlocked,
    /// The user's console session became active (for example, returning via Fast User Switching).
    ///
    /// Emitted on macOS via `NSWorkspaceSessionDidBecomeActiveNotification`. Windows and Linux
    /// do not currently emit this event; headless scripts deliver it with
    /// `{"power": "session-active"}`.
    SessionActive,
    /// The user's console session resigned active status (for example, switching away via Fast
    /// User Switching).
    ///
    /// Emitted on macOS via `NSWorkspaceSessionDidResignActiveNotification`. Windows and Linux
    /// do not currently emit this event; headless scripts deliver it with
    /// `{"power": "session-inactive"}`.
    SessionInactive,
}

/// [`App::on_power`](crate::App::on_power)'s hook signature.
pub(crate) type OnPower<S> = fn(&mut S, PowerEvent, &mut crate::Tx);

/// Shared emitter handed to platform power watchers so notifications from OS callbacks or D-Bus
/// threads wake the event loop with [`WakeEvent::Power`](crate::window::WakeEvent::Power).
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(
    not(any(
        target_os = "macos",
        target_os = "windows",
        all(target_os = "linux", feature = "dbus"),
    )),
    allow(dead_code)
)]
pub(crate) type PowerEmit = std::sync::Arc<dyn Fn(PowerEvent) + Send + Sync>;

/// macOS sleep/wake tracking state so normal user wakes emit `DidWake { user: true }` once
/// regardless of whether `NSWorkspaceScreensDidWakeNotification` arrives before or after
/// `NSWorkspaceDidWakeNotification`, while dark wakes emit `DidWake { user: false }` first and
/// upgrade to `DidWake { user: true }` if displays later wake.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum MacWakeState {
    /// Normal awake state; display-only idle wakes do not emit system `DidWake`.
    #[default]
    Awake,
    /// `NSWorkspaceWillSleepNotification` fired; system is sleeping.
    Sleeping,
    /// `NSWorkspaceScreensDidWakeNotification` arrived while `Sleeping`, ahead of
    /// `NSWorkspaceDidWakeNotification`; the upcoming `DidWake` reports `user: true`.
    WakingUser,
    /// `NSWorkspaceDidWakeNotification` arrived while the main display was still asleep (dark
    /// wake); a subsequent `NSWorkspaceScreensDidWakeNotification` emits `DidWake { user: true }`.
    DarkAwake,
}

/// Notifications observed on macOS by `MacPowerWatch`.
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MacSignal {
    WillSleep,
    DidWake { display_asleep: bool },
    ScreensDidWake,
    ScreenLocked,
    ScreenUnlocked,
    SessionActive,
    SessionInactive,
}

/// Pure transition function mapping a macOS workspace / distributed notification into a
/// [`PowerEvent`].
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub(crate) fn step_mac(state: &mut MacWakeState, signal: MacSignal) -> Option<PowerEvent> {
    match signal {
        MacSignal::WillSleep => {
            *state = MacWakeState::Sleeping;
            Some(PowerEvent::WillSleep)
        }
        MacSignal::DidWake { display_asleep } => {
            let user = matches!(*state, MacWakeState::WakingUser) || !display_asleep;
            *state = if user { MacWakeState::Awake } else { MacWakeState::DarkAwake };
            Some(PowerEvent::DidWake { user })
        }
        MacSignal::ScreensDidWake => match *state {
            MacWakeState::Sleeping => {
                *state = MacWakeState::WakingUser;
                None
            }
            MacWakeState::DarkAwake => {
                *state = MacWakeState::Awake;
                Some(PowerEvent::DidWake { user: true })
            }
            MacWakeState::Awake | MacWakeState::WakingUser => None,
        },
        MacSignal::ScreenLocked => Some(PowerEvent::ScreenLocked),
        MacSignal::ScreenUnlocked => Some(PowerEvent::ScreenUnlocked),
        MacSignal::SessionActive => Some(PowerEvent::SessionActive),
        MacSignal::SessionInactive => Some(PowerEvent::SessionInactive),
    }
}

/// Win32 `PBT_APMSUSPEND` (`WM_POWERBROADCAST` `wParam`).
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) const WIN_PBT_APMSUSPEND: usize = 0x0004;
/// Win32 `PBT_APMRESUMESUSPEND` (`WM_POWERBROADCAST` `wParam`).
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) const WIN_PBT_APMRESUMESUSPEND: usize = 0x0007;
/// Win32 `PBT_APMRESUMEAUTOMATIC` (`WM_POWERBROADCAST` `wParam`).
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) const WIN_PBT_APMRESUMEAUTOMATIC: usize = 0x0012;
/// Win32 `WTS_SESSION_LOCK` (`WM_WTSSESSION_CHANGE` `wParam`).
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) const WIN_WTS_SESSION_LOCK: usize = 0x0007;
/// Win32 `WTS_SESSION_UNLOCK` (`WM_WTSSESSION_CHANGE` `wParam`).
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) const WIN_WTS_SESSION_UNLOCK: usize = 0x0008;

/// Windows wake-deduplication state: interactive resumes send `PBT_APMRESUMEAUTOMATIC` (with
/// `IsSystemResumeAutomatic() == FALSE`) followed immediately by `PBT_APMRESUMESUSPEND`, while
/// automatic/dark resumes send `PBT_APMRESUMEAUTOMATIC` (`TRUE`) and only later send
/// `PBT_APMRESUMESUSPEND` if the user returns.
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WinWakeState {
    #[default]
    Awake,
    Sleeping,
    /// `PBT_APMRESUMEAUTOMATIC` arrived with `is_resume_automatic == true` (dark wake).
    DarkAwake,
    /// `PBT_APMRESUMEAUTOMATIC` arrived with `is_resume_automatic == false` and already emitted
    /// `DidWake { user: true }`; absorb the paired `PBT_APMRESUMESUSPEND`.
    UserWoke,
}

/// Pure transition function mapping a Windows `WM_POWERBROADCAST` `wParam` into a
/// [`PowerEvent`].
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) fn step_win_power(
    state: &mut WinWakeState,
    wparam: usize,
    is_resume_automatic: impl FnOnce() -> bool,
) -> Option<PowerEvent> {
    match wparam {
        WIN_PBT_APMSUSPEND => {
            *state = WinWakeState::Sleeping;
            Some(PowerEvent::WillSleep)
        }
        WIN_PBT_APMRESUMEAUTOMATIC => {
            let automatic = is_resume_automatic();
            *state = if automatic { WinWakeState::DarkAwake } else { WinWakeState::UserWoke };
            Some(PowerEvent::DidWake { user: !automatic })
        }
        WIN_PBT_APMRESUMESUSPEND => match *state {
            WinWakeState::UserWoke => {
                *state = WinWakeState::Awake;
                None
            }
            WinWakeState::Awake | WinWakeState::Sleeping | WinWakeState::DarkAwake => {
                *state = WinWakeState::Awake;
                Some(PowerEvent::DidWake { user: true })
            }
        },
        _ => None,
    }
}

/// Pure mapper translating a Windows `WM_WTSSESSION_CHANGE` `wParam` into a [`PowerEvent`].
#[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
pub(crate) fn map_win_session_change(wparam: usize) -> Option<PowerEvent> {
    match wparam {
        WIN_WTS_SESSION_LOCK => Some(PowerEvent::ScreenLocked),
        WIN_WTS_SESSION_UNLOCK => Some(PowerEvent::ScreenUnlocked),
        _ => None,
    }
}

/// Pure mapper translating a systemd-logind `PrepareForSleep(bool)` D-Bus signal into a
/// [`PowerEvent`].
#[cfg_attr(not(any(test, all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
pub(crate) fn map_logind_prepare_for_sleep(going_to_sleep: bool) -> PowerEvent {
    if going_to_sleep {
        PowerEvent::WillSleep
    } else {
        PowerEvent::DidWake { user: true }
    }
}

/// Pure deduplicating mapper for systemd-logind session `LockedHint` property updates.
#[cfg_attr(not(any(test, all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
pub(crate) fn step_logind_locked_hint(
    last_locked: &mut Option<bool>,
    locked: bool,
) -> Option<PowerEvent> {
    if *last_locked == Some(locked) {
        return None;
    }
    *last_locked = Some(locked);
    Some(if locked { PowerEvent::ScreenLocked } else { PowerEvent::ScreenUnlocked })
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
#[allow(dead_code)] // Variants hold RAII platform watchers for their Drop impls.
enum PlatformPowerWatch {
    #[default]
    None,
    #[cfg(target_os = "macos")]
    MacOS(macos::MacPowerWatch),
    #[cfg(target_os = "windows")]
    Win32(win32::Win32PowerWatch),
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    Linux(linux::LinuxPowerWatch),
}

/// Event-loop subsystem owning the platform power and session-lock watcher.
///
/// Starts lazily when at least one live host registers [`App::on_power`](crate::App::on_power)
/// and tears down when no live host watches power events or the event loop exits.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub(crate) struct PowerWatch {
    started: bool,
    platform: PlatformPowerWatch,
}

#[cfg(not(target_arch = "wasm32"))]
impl PowerWatch {
    /// Starts the platform watcher once any live host has `App::on_power`, or tears it down if
    /// no live host remains that listens for power events.
    pub(crate) fn sync(
        &mut self,
        hosts: &[Option<Box<dyn crate::window::AnyHost>>],
        proxy: &winit::event_loop::EventLoopProxy<crate::window::WakeEvent>,
    ) {
        let needed = hosts.iter().flatten().any(|h| !h.finished() && h.has_power_hook());
        if !needed {
            self.shutdown();
            return;
        }
        if self.started {
            return;
        }
        self.started = true;
        self.start_platform(proxy);
    }

    fn start_platform(
        &mut self,
        proxy: &winit::event_loop::EventLoopProxy<crate::window::WakeEvent>,
    ) {
        #[cfg(target_os = "macos")]
        {
            let wake_proxy = proxy.clone();
            let emit: PowerEmit = std::sync::Arc::new(move |event| {
                wake_proxy.send_event(crate::window::WakeEvent::Power(event)).ok();
            });
            if let Some(watch) = macos::MacPowerWatch::new(emit) {
                self.platform = PlatformPowerWatch::MacOS(watch);
            }
        }
        #[cfg(target_os = "windows")]
        {
            let wake_proxy = proxy.clone();
            let emit: PowerEmit = std::sync::Arc::new(move |event| {
                wake_proxy.send_event(crate::window::WakeEvent::Power(event)).ok();
            });
            if let Some(watch) = win32::Win32PowerWatch::new(emit) {
                self.platform = PlatformPowerWatch::Win32(watch);
            }
        }
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        {
            let wake_proxy = proxy.clone();
            let emit: PowerEmit = std::sync::Arc::new(move |event| {
                wake_proxy.send_event(crate::window::WakeEvent::Power(event)).ok();
            });
            if let Some(watch) = linux::LinuxPowerWatch::new(emit) {
                self.platform = PlatformPowerWatch::Linux(watch);
            }
        }
        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            all(target_os = "linux", feature = "dbus"),
        )))]
        {
            let _ = proxy;
        }
    }

    /// Tears down the platform watcher before the event loop closes.
    pub(crate) fn shutdown(&mut self) {
        self.platform = PlatformPowerWatch::None;
        self.started = false;
    }
}

#[cfg(test)]
#[path = "power/tests.rs"]
mod tests;
