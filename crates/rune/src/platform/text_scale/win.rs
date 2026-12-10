//! Windows text-size settings and change notifications.

use std::sync::{Arc, Mutex, Weak, atomic::{AtomicU32, Ordering}};
use winit::window::Window;

use super::{DEFAULT, from_f64, from_windows_percent};

/// Cached scale factor stored as `f32::to_bits()`; `0` means not yet sampled.
static CACHED: AtomicU32 = AtomicU32::new(0);
static WINDOWS: Mutex<Vec<Weak<Window>>> = Mutex::new(Vec::new());

fn store(scale: f32) -> bool {
    let bits = scale.to_bits();
    let prev = CACHED.swap(bits, Ordering::AcqRel);
    prev != 0 && prev != bits
}

fn read_registry() -> Option<f32> {
    let key = windows_registry::CURRENT_USER.open("Software\\Microsoft\\Accessibility").ok()?;
    let percent = key.get_u32("TextScaleFactor").ok()?;
    from_windows_percent(percent)
}

pub(super) fn current() -> f32 {
    let scale = read_registry().unwrap_or(DEFAULT);
    CACHED.store(scale.to_bits(), Ordering::Release);
    scale
}

pub(super) fn cached() -> f32 {
    let bits = CACHED.load(Ordering::Acquire);
    if bits == 0 { DEFAULT } else { f32::from_bits(bits) }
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

/// Reads `Windows.UI.ViewManagement.UISettings::TextScaleFactor` directly.
#[cfg(test)]
pub(super) fn read_ui_settings() -> Option<f32> {
    let settings = crate::platform::win32::winrt::shared_ui_settings()?;
    settings.TextScaleFactor().ok().and_then(from_f64)
}

pub(super) fn follow(window: &Arc<Window>) {
    let weak = Arc::downgrade(window);
    let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    windows.retain(|w| w.strong_count() > 0);
    if !windows.iter().any(|w| w.ptr_eq(&weak)) {
        windows.push(weak);
    }
    drop(windows);
    crate::platform::win32::winrt::ensure_ui_settings_watch();
}

pub(super) fn attach_ui_settings(settings: &windows::UI::ViewManagement::UISettings) {
    use windows::Foundation::TypedEventHandler;
    use windows::UI::ViewManagement::UISettings;
    use windows::core::IInspectable;

    if let Ok(factor) = settings.TextScaleFactor()
        && let Some(scale) = from_f64(factor)
        && store(scale)
    {
        redraw_windows();
    }
    let handler = TypedEventHandler::<UISettings, IInspectable>::new(|sender, _| {
        if let Some(s) = sender.as_ref()
            && let Ok(factor) = s.TextScaleFactor()
            && let Some(scale) = from_f64(factor)
            && store(scale)
        {
            redraw_windows();
        }
        Ok(())
    });
    settings.TextScaleFactorChanged(&handler).ok();
}
