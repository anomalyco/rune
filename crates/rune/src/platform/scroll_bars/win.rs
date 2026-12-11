use std::sync::{Arc, Mutex, Weak};
use winit::window::Window;

use super::{
    SystemScrollBars, WindowsCache, from_windows_auto_hide, resolve_windows_scroll_bars,
};

static CACHED: WindowsCache = WindowsCache::new();
static WINDOWS: Mutex<Vec<Weak<Window>>> = Mutex::new(Vec::new());

fn read_registry() -> Option<u32> {
    windows_registry::CURRENT_USER
        .open(r"Control Panel\Accessibility")
        .and_then(|key| key.get_u32("DynamicScrollbars"))
        .ok()
}

fn read_live() -> SystemScrollBars {
    let auto_hide = crate::platform::win32::winrt::shared_ui_settings_if_ready()
        .and_then(|s| s.AutoHideScrollBars().ok());
    let dynamic = if auto_hide.is_none() { read_registry() } else { None };
    resolve_windows_scroll_bars(auto_hide, dynamic)
}

pub(super) fn generation() -> u64 {
    CACHED.paint_generation()
}

pub(super) fn current() -> SystemScrollBars {
    CACHED.get_or_init(|| read_live().bars)
}

pub(super) fn reread() -> SystemScrollBars {
    CACHED.refresh(read_live().bars).0
}

pub(super) fn notify_wm_setting_change() {
    if CACHED.refresh(read_live().bars).1 {
        redraw_windows();
    }
}

fn redraw_windows() {
    let live: Vec<_> = {
        let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
        windows.retain(|w| w.strong_count() > 0);
        windows.iter().filter_map(Weak::upgrade).collect()
    };
    for window in live {
        window.request_redraw();
    }
}

/// Reads `Windows.UI.ViewManagement.UISettings::AutoHideScrollBars` directly.
#[cfg(test)]
pub(super) fn read_ui_settings() -> Option<bool> {
    let settings = crate::platform::win32::winrt::shared_ui_settings()?;
    settings.AutoHideScrollBars().ok()
}

pub(super) fn watch() {
    crate::platform::win32::winrt::ensure_ui_settings_watch();
}

pub(super) fn follow(window: &Arc<Window>) {
    let weak = Arc::downgrade(window);
    let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    windows.retain(|w| w.strong_count() > 0);
    if !windows.iter().any(|w| w.ptr_eq(&weak)) {
        windows.push(weak);
    }
    drop(windows);
    watch();
}

pub(super) fn attach_ui_settings(settings: &windows::UI::ViewManagement::UISettings) {
    use windows::Foundation::TypedEventHandler;
    use windows::UI::ViewManagement::{UISettings, UISettingsAutoHideScrollBarsChangedEventArgs};

    // `AutoHideScrollBars` requires `IUISettings5` (Windows 10 1809 / build 17763+); on older
    // builds `cast::<IUISettings5>` returns `E_NOINTERFACE` and we stay on the registry +
    // `WM_SETTINGCHANGE` path.
    let Ok(auto_hide) = settings.AutoHideScrollBars() else { return };
    if CACHED.refresh(from_windows_auto_hide(auto_hide)).1 {
        redraw_windows();
    }
    let handler =
        TypedEventHandler::<UISettings, UISettingsAutoHideScrollBarsChangedEventArgs>::new(
            |sender, _| {
                if let Some(s) = sender.as_ref()
                    && let Ok(auto_hide) = s.AutoHideScrollBars()
                    && CACHED.refresh(from_windows_auto_hide(auto_hide)).1
                {
                    redraw_windows();
                }
                Ok(())
            },
        );
    settings.AutoHideScrollBarsChanged(&handler).ok();
}
