//! Win32 monitor snapshot tests verifying lazy fullscreen video-mode enumeration.

use crate::dpi::{PhysicalPosition, PhysicalSize};
use crate::monitor::{MonitorInfo, MonitorNativeId};

#[test]
fn primary_monitor_populates_metadata_with_lazy_video_modes_uninitialized() {
    let mon = super::primary_monitor();
    assert!(mon.has_lazy_video_modes(), "Win32 monitors must use lazy video-mode loading");
    assert!(
        !mon.has_loaded_lazy_video_modes(),
        "building MonitorHandle must not eagerly enumerate EnumDisplaySettingsExW modes"
    );

    let size = mon.size();
    let scale = mon.scale_factor();
    let refresh = mon.refresh_rate_millihertz();
    let _name = mon.name();
    let _pos = mon.position();
    let native = mon.native_id_info().clone();
    let cloned = mon.clone();
    let _debug = format!("{mon:?}");

    assert!(scale > 0.0 && scale.is_finite(), "scale factor must be positive and finite");
    assert!(matches!(native, MonitorNativeId::Windows { .. }));
    assert_eq!(mon, cloned);
    if size.width > 0 && size.height > 0 {
        if let Some(mhz) = refresh {
            assert!(mhz > 0, "refresh rate millihertz must be non-zero when reported");
        }
    }
    assert!(
        !mon.has_loaded_lazy_video_modes(),
        "metadata queries, cloning, Debug, and Eq must not initialize lazy video modes"
    );

    let modes: Vec<_> = mon.video_modes().collect();
    assert!(
        mon.has_loaded_lazy_video_modes(),
        "calling video_modes() must initialize the lazy Win32 video-mode cache"
    );
    assert_eq!(mon.info().video_modes.len(), modes.len());
}

#[test]
fn load_win32_video_modes_handles_empty_device_name_and_non_windows_id() {
    let base = MonitorInfo {
        name: None,
        size: PhysicalSize::new(0, 0),
        position: PhysicalPosition::new(0, 0),
        scale_factor: 1.0,
        refresh_rate_millihertz: None,
        native_id: MonitorNativeId::Windows { hmonitor: 0, device_name: String::new() },
        video_modes: Vec::new(),
    };
    assert!(super::load_win32_video_modes(&base).is_empty());

    let non_win = MonitorInfo { native_id: MonitorNativeId::Unknown(0), ..base };
    assert!(super::load_win32_video_modes(&non_win).is_empty());
}
