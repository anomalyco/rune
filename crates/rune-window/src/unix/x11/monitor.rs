//! XRandR monitor enumeration and Xft/XSettings/RandR DPI calculation.

use std::str::FromStr;

use rune_core::linux_x11::{self as x11, randr};

use crate::dpi::{PhysicalPosition, PhysicalSize, validate_scale_factor};
use crate::monitor::{MonitorHandle, MonitorInfo, MonitorNativeId, VideoModeInfo};

use super::connection::XConnection;

/// Maximum X11 DPI scale factor accepted from RandR, Xft/XSettings, or `WINIT_X11_SCALE_FACTOR`.
pub(crate) const MAX_X11_SCALE_FACTOR: f64 = 20.0;

/// Returns `true` if `scale` is a valid positive, finite, normal scale factor within
/// [`MAX_X11_SCALE_FACTOR`].
#[inline]
pub(crate) fn is_valid_x11_scale_factor(scale: f64) -> bool {
    validate_scale_factor(scale) && scale <= MAX_X11_SCALE_FACTOR
}

/// Computes a quantized 1/12th-step scale factor from physical pixel and millimeter extents.
pub(crate) fn calc_dpi_factor(
    (width_px, height_px): (u32, u32),
    (width_mm, height_mm): (u64, u64),
) -> f64 {
    if width_mm == 0 || height_mm == 0 {
        return 1.0;
    }
    let ppmm =
        ((f64::from(width_px) * f64::from(height_px)) / (width_mm as f64 * height_mm as f64)).sqrt();
    let dpi_factor = ((ppmm * (12.0 * 25.4 / 96.0)).round() / 12.0).max(1.0);
    if is_valid_x11_scale_factor(dpi_factor) {
        dpi_factor
    } else {
        1.0
    }
}

fn mode_refresh_rate_millihertz(mode: &randr::ModeInfo) -> Option<u32> {
    let denom = u64::from(mode.htotal) * u64::from(mode.vtotal);
    if denom == 0 || mode.dot_clock == 0 {
        return None;
    }
    let mut mhz = (u64::from(mode.dot_clock) * 1000) / denom;
    if mode.mode_flags.contains(randr::ModeFlag::DOUBLE_SCAN) {
        mhz /= 2;
    }
    if mode.mode_flags.contains(randr::ModeFlag::INTERLACE) {
        mhz *= 2;
    }
    u32::try_from(mhz).ok().filter(|&v| v > 0)
}

impl XConnection {
    /// Returns DPI from XSettings (`Xft/DPI`) or `RESOURCE_MANAGER` (`Xft.dpi`).
    pub(crate) fn get_xft_dpi(&self) -> Option<f64> {
        if let Some(dpi) = self.xsettings_dpi() {
            return Some(dpi);
        }
        self.database()
            .get_string("Xft.dpi", "")
            .and_then(|s| f64::from_str(s).ok())
            .filter(|&d| d > 0.0 && d.is_finite())
    }

    fn resolve_scale_factor(&self, px: (u32, u32), mm: (u64, u64)) -> f64 {
        if let Some(var) = rune_core::env::var("WINIT_X11_SCALE_FACTOR") {
            let trimmed = var.trim();
            if trimmed.eq_ignore_ascii_case("randr") {
                return calc_dpi_factor(px, mm);
            }
            if let Ok(val) = f64::from_str(trimmed) {
                if is_valid_x11_scale_factor(val) {
                    return val;
                }
            }
        }
        if let Some(dpi) = self.get_xft_dpi() {
            let scale = dpi / 96.0;
            if is_valid_x11_scale_factor(scale) {
                return scale;
            }
        }
        calc_dpi_factor(px, mm)
    }

    pub(crate) fn invalidate_monitor_cache(&self) {
        *self.monitor_cache.lock().unwrap() = None;
    }

    /// Queries XRandR CRTCs/outputs (cached until RandR notifies a change).
    pub(crate) fn available_monitors(&self) -> Vec<MonitorHandle> {
        if let Some(cached) = self.monitor_cache.lock().unwrap().as_ref() {
            return cached.clone();
        }
        let monitors = self.query_monitors();
        *self.monitor_cache.lock().unwrap() = Some(monitors.clone());
        monitors
    }

    pub(crate) fn primary_monitor(&self) -> Option<MonitorHandle> {
        let root = self.default_root().root;
        let primary_output = self
            .xcb()
            .randr_get_output_primary(root)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| r.output)
            .unwrap_or(x11::NONE);
        let monitors = self.available_monitors();
        if primary_output != x11::NONE {
            if let Ok(c) = self.xcb().randr_get_output_info(primary_output, x11::CURRENT_TIME) {
                if let Ok(info) = c.reply() {
                    if let Some(m) = monitors
                        .iter()
                        .find(|m| *m.native_id_info() == MonitorNativeId::X11(info.crtc))
                    {
                        return Some(m.clone());
                    }
                }
            }
        }
        monitors.into_iter().next()
    }

    /// Finds the monitor containing physical point `(x, y)`, falling back to primary.
    pub(crate) fn monitor_at_point(&self, x: i32, y: i32) -> Option<MonitorHandle> {
        let monitors = self.available_monitors();
        monitors
            .iter()
            .find(|m| {
                let pos = m.position();
                let sz = m.size();
                x >= pos.x
                    && y >= pos.y
                    && x < pos.x.saturating_add(i32::try_from(sz.width).unwrap_or(i32::MAX))
                    && y < pos.y.saturating_add(i32::try_from(sz.height).unwrap_or(i32::MAX))
            })
            .cloned()
            .or_else(|| self.primary_monitor())
    }

    fn query_monitors(&self) -> Vec<MonitorHandle> {
        let root = self.default_root();
        let bit_depth = u16::from(root.root_depth);
        if self.randr_version() < (1, 2) {
            return vec![self.fallback_screen_monitor()];
        }
        let resources = if self.randr_version() >= (1, 3) {
            self.xcb()
                .randr_get_screen_resources_current(root.root)
                .ok()
                .and_then(|c| c.reply().ok())
                .map(|r| (r.crtcs, r.modes))
        } else {
            self.xcb()
                .randr_get_screen_resources(root.root)
                .ok()
                .and_then(|c| c.reply().ok())
                .map(|r| (r.crtcs, r.modes))
        };
        let Some((crtcs, resource_modes)) = resources else {
            return vec![self.fallback_screen_monitor()];
        };

        let mut handles = Vec::new();
        for crtc_id in crtcs {
            let Ok(crtc) = self
                .xcb()
                .randr_get_crtc_info(crtc_id, x11::CURRENT_TIME)
                .map(|c| c.reply())
            else {
                continue;
            };
            let Ok(crtc) = crtc else {
                continue;
            };
            if crtc.width == 0 || crtc.height == 0 || crtc.outputs.is_empty() {
                continue;
            }
            let Ok(out_info) = self
                .xcb()
                .randr_get_output_info(crtc.outputs[0], x11::CURRENT_TIME)
                .map(|c| c.reply())
            else {
                continue;
            };
            let Ok(out_info) = out_info else {
                continue;
            };

            let name = String::from_utf8(out_info.name).ok().filter(|s| !s.is_empty());
            let scale_factor = self.resolve_scale_factor(
                (u32::from(crtc.width), u32::from(crtc.height)),
                (u64::from(out_info.mm_width), u64::from(out_info.mm_height)),
            );
            let active_refresh = resource_modes
                .iter()
                .find(|m| m.id == crtc.mode)
                .and_then(mode_refresh_rate_millihertz);
            let video_modes = resource_modes
                .iter()
                .filter(|m| out_info.modes.contains(&m.id))
                .map(|m| VideoModeInfo {
                    size: PhysicalSize::new(u32::from(m.width), u32::from(m.height)),
                    bit_depth,
                    refresh_rate_millihertz: mode_refresh_rate_millihertz(m).unwrap_or(0),
                })
                .collect();

            handles.push(MonitorHandle::new(MonitorInfo {
                name,
                size: PhysicalSize::new(u32::from(crtc.width), u32::from(crtc.height)),
                position: PhysicalPosition::new(i32::from(crtc.x), i32::from(crtc.y)),
                scale_factor,
                refresh_rate_millihertz: active_refresh,
                native_id: MonitorNativeId::X11(crtc_id),
                video_modes,
            }));
        }

        if handles.is_empty() {
            handles.push(self.fallback_screen_monitor());
        }
        handles
    }

    fn fallback_screen_monitor(&self) -> MonitorHandle {
        let root = self.default_root();
        let w = u32::from(root.width_in_pixels);
        let h = u32::from(root.height_in_pixels);
        let scale_factor = self.resolve_scale_factor(
            (w, h),
            (u64::from(root.width_in_millimeters), u64::from(root.height_in_millimeters)),
        );
        MonitorHandle::new(MonitorInfo {
            name: None,
            size: PhysicalSize::new(w, h),
            position: PhysicalPosition::new(0, 0),
            scale_factor,
            refresh_rate_millihertz: None,
            native_id: MonitorNativeId::X11(0),
            video_modes: Vec::new(),
        })
    }
}