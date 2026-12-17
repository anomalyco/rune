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
    let key = rune_core::win_reg::CURRENT_USER.open("Software\\Microsoft\\Accessibility").ok()?;
    let percent = crate::platform::win32::win_com::read_u32_lossless(&key, "TextScaleFactor")?;
    from_windows_percent(percent)
}

#[doc(hidden)] pub fn current() -> f32 {
    let scale = read_registry().unwrap_or(DEFAULT);
    CACHED.store(scale.to_bits(), Ordering::Release);
    scale
}

#[doc(hidden)] pub fn cached() -> f32 {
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
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn read_ui_settings() -> Option<f32> {
    let settings = crate::platform::win32::winrt::shared_ui_settings()?;
    settings.text_scale_factor().ok().and_then(from_f64)
}

#[doc(hidden)] pub fn follow(window: &Arc<Window>) {
    let weak = Arc::downgrade(window);
    let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    windows.retain(|w| w.strong_count() > 0);
    if !windows.iter().any(|w| w.ptr_eq(&weak)) {
        windows.push(weak);
    }
    drop(windows);
    crate::platform::win32::winrt::ensure_ui_settings_watch();
}

#[doc(hidden)] pub fn attach_ui_settings(settings: &crate::platform::win32::win_com::ui_settings::UISettings) {
    if let Ok(factor) = settings.text_scale_factor()
        && let Some(scale) = from_f64(factor)
        && store(scale)
    {
        redraw_windows();
    }
    settings
        .text_scale_factor_changed(|sender| {
            if let Some(s) = sender
                && let Ok(factor) = s.text_scale_factor()
                && let Some(scale) = from_f64(factor)
                && store(scale)
            {
                redraw_windows();
            }
        })
        .ok();
}
