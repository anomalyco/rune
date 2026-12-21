//! XRandR monitor enumeration and Xft/XSettings/RandR DPI calculation.

use std::str::FromStr;

use rune_x11::{self as x11, randr};

use crate::dpi::{PhysicalPosition, PhysicalSize, validate_scale_factor};
use crate::monitor::{MonitorHandle, MonitorInfo, MonitorNativeId, VideoModeInfo};

use super::connection::XConnection;

/// Maximum X11 DPI scale factor accepted from RandR, Xft/XSettings, or `WINIT_X11_SCALE_FACTOR`.
pub(crate) const MAX_X11_SCALE_FACTOR: f64 = 20.0;

/// Output-mode count above which [`collect_output_video_modes`] sorts `output_modes` in place for
/// binary search instead of scanning linearly.
const MODE_SORT_THRESHOLD: usize = 8;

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

/// Moves the primary monitor entry to index `0` while preserving the relative order of the rest.
fn promote_primary_monitor<T>(items: &mut [T], primary_index: Option<usize>) {
    if let Some(pos) = primary_index {
        if pos > 0 && pos < items.len() {
            items[..=pos].rotate_right(1);
        }
    }
}

/// Filters `resource_modes` down to the IDs advertised in `output_modes`, preserving
/// `resource_modes` order without allocating a lookup map.
fn collect_output_video_modes(
    resource_modes: &[randr::ModeInfo],
    output_modes: &mut [randr::Mode],
    bit_depth: u16,
) -> Vec<VideoModeInfo> {
    if output_modes.is_empty() || resource_modes.is_empty() {
        return Vec::new();
    }
    let use_binary_search = output_modes.len() > MODE_SORT_THRESHOLD;
    if use_binary_search {
        output_modes.sort_unstable();
    }
    resource_modes
        .iter()
        .filter(|m| {
            if use_binary_search {
                output_modes.binary_search(&m.id).is_ok()
            } else {
                output_modes.contains(&m.id)
            }
        })
        .map(|m| VideoModeInfo {
            size: PhysicalSize::new(u32::from(m.width), u32::from(m.height)),
            bit_depth,
            refresh_rate_millihertz: mode_refresh_rate_millihertz(m).unwrap_or(0),
        })
        .collect()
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

    /// Queries XRandR CRTCs/outputs with the primary monitor first (cached until RandR notifies a
    /// change).
    pub(crate) fn available_monitors(&self) -> Vec<MonitorHandle> {
        if let Some(cached) = self.monitor_cache.lock().unwrap().as_ref() {
            return cached.clone();
        }
        let monitors = self.query_monitors();
        *self.monitor_cache.lock().unwrap() = Some(monitors.clone());
        monitors
    }

    /// Returns the primary X11 monitor from the cached monitor list without extra X11 round-trips
    /// once [`Self::available_monitors`] has populated the cache.
    pub(crate) fn primary_monitor(&self) -> Option<MonitorHandle> {
        self.available_monitors().into_iter().next()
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
        let root_window = root.root;
        let bit_depth = u16::from(root.root_depth);
        let randr_version = self.randr_version();
        if randr_version < (1, 2) {
            return vec![self.fallback_screen_monitor()];
        }
        let xcb = self.xcb();
        let resources_cookie = if randr_version >= (1, 3) {
            xcb.randr_get_screen_resources_current(root_window)
        } else {
            xcb.randr_get_screen_resources(root_window)
        };
        let Ok(resources_cookie) = resources_cookie else {
            return vec![self.fallback_screen_monitor()];
        };
        let primary_cookie = if randr_version >= (1, 3) {
            xcb.randr_get_output_primary(root_window).ok()
        } else {
            None
        };
        xcb.flush().ok();

        let Ok(resources) = resources_cookie.reply() else {
            return vec![self.fallback_screen_monitor()];
        };
        let primary_output = primary_cookie
            .and_then(|c| c.reply().ok())
            .map_or(x11::NONE, |r| r.output);
        let crtcs = resources.crtcs;
        let resource_modes = resources.modes;

        // Wave 1: pipeline every `GetCrtcInfo` request behind a single flush.
        let mut crtc_cookies = Vec::with_capacity(crtcs.len());
        for crtc_id in crtcs {
            if let Ok(cookie) = xcb.randr_get_crtc_info(crtc_id, x11::CURRENT_TIME) {
                crtc_cookies.push((crtc_id, cookie));
            }
        }
        if !crtc_cookies.is_empty() {
            xcb.flush().ok();
        }

        let mut active_crtcs = Vec::with_capacity(crtc_cookies.len());
        for (crtc_id, cookie) in crtc_cookies {
            let Ok(crtc) = cookie.reply() else {
                continue;
            };
            if crtc.width == 0 || crtc.height == 0 || crtc.outputs.is_empty() {
                continue;
            }
            active_crtcs.push((crtc_id, crtc));
        }

        // Wave 2: pipeline every active `GetOutputInfo` request behind a single flush.
        let mut output_cookies = Vec::with_capacity(active_crtcs.len());
        for (crtc_id, crtc) in active_crtcs {
            let output_id = crtc.outputs[0];
            if let Ok(cookie) = xcb.randr_get_output_info(output_id, x11::CURRENT_TIME) {
                output_cookies.push((crtc_id, crtc, cookie));
            }
        }
        if !output_cookies.is_empty() {
            xcb.flush().ok();
        }

        let mut handles = Vec::with_capacity(output_cookies.len());
        let mut primary_index = None;
        for (crtc_id, crtc, cookie) in output_cookies {
            let Ok(mut out_info) = cookie.reply() else {
                continue;
            };
            let is_primary = primary_output != x11::NONE && crtc.outputs.contains(&primary_output);
            let name = String::from_utf8(out_info.name).ok().filter(|s| !s.is_empty());
            let scale_factor = self.resolve_scale_factor(
                (u32::from(crtc.width), u32::from(crtc.height)),
                (u64::from(out_info.mm_width), u64::from(out_info.mm_height)),
            );
            let active_refresh = resource_modes
                .iter()
                .find(|m| m.id == crtc.mode)
                .and_then(mode_refresh_rate_millihertz);
            let video_modes =
                collect_output_video_modes(&resource_modes, &mut out_info.modes, bit_depth);

            if is_primary && primary_index.is_none() {
                primary_index = Some(handles.len());
            }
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

        promote_primary_monitor(&mut handles, primary_index);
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

#[cfg(test)]
mod tests {
    use rune_x11::randr;

    use super::{MODE_SORT_THRESHOLD, collect_output_video_modes, promote_primary_monitor};
    use crate::dpi::PhysicalSize;

    fn make_mode(
        id: u32,
        width: u16,
        height: u16,
        dot_clock: u32,
        htotal: u16,
        vtotal: u16,
    ) -> randr::ModeInfo {
        randr::ModeInfo {
            id,
            width,
            height,
            dot_clock,
            hsync_start: 0,
            hsync_end: 0,
            htotal,
            hskew: 0,
            vsync_start: 0,
            vsync_end: 0,
            vtotal,
            name_len: 0,
            mode_flags: randr::ModeFlag(0),
        }
    }

    #[test]
    fn promote_primary_monitor_moves_target_to_front_preserving_order() {
        let mut none_case = [1, 2, 3];
        promote_primary_monitor(&mut none_case, None);
        assert_eq!(none_case, [1, 2, 3]);

        let mut already_first = [1, 2, 3];
        promote_primary_monitor(&mut already_first, Some(0));
        assert_eq!(already_first, [1, 2, 3]);

        let mut last = [1, 2, 3];
        promote_primary_monitor(&mut last, Some(2));
        assert_eq!(last, [3, 1, 2]);

        let mut middle = [10, 20, 30, 40];
        promote_primary_monitor(&mut middle, Some(1));
        assert_eq!(middle, [20, 10, 30, 40]);

        let mut out_of_bounds = [1, 2, 3];
        promote_primary_monitor(&mut out_of_bounds, Some(3));
        assert_eq!(out_of_bounds, [1, 2, 3]);

        let mut empty: [u32; 0] = [];
        promote_primary_monitor(&mut empty, Some(0));
        promote_primary_monitor(&mut empty, None);
        assert!(empty.is_empty());
    }

    #[test]
    fn collect_output_video_modes_matches_linear_and_sorted_paths() {
        let resources = [
            make_mode(5, 640, 480, 0, 0, 0),
            make_mode(100, 1920, 1080, 148_500_000, 2200, 1125),
            make_mode(15, 800, 600, 0, 0, 0),
            make_mode(30, 2560, 1440, 0, 0, 0),
            make_mode(10, 1280, 720, 0, 0, 0),
        ];

        assert!(collect_output_video_modes(&resources, &mut [], 24).is_empty());
        assert!(collect_output_video_modes(&[], &mut [10, 30], 24).is_empty());

        let mut small = [30, 100, 999];
        assert!(small.len() <= MODE_SORT_THRESHOLD);
        let small_modes = collect_output_video_modes(&resources, &mut small, 24);
        assert_eq!(small_modes.len(), 2);
        assert_eq!(small_modes[0].size, PhysicalSize::new(1920, 1080));
        assert_eq!(small_modes[0].bit_depth, 24);
        assert_eq!(small_modes[0].refresh_rate_millihertz, 60_000);
        assert_eq!(small_modes[1].size, PhysicalSize::new(2560, 1440));
        assert_eq!(small_modes[1].refresh_rate_millihertz, 0);

        let mut large = [100, 90, 80, 70, 60, 50, 40, 30, 20, 10, 30, 100];
        assert!(large.len() > MODE_SORT_THRESHOLD);
        let large_modes = collect_output_video_modes(&resources, &mut large, 30);
        let widths: Vec<u32> = large_modes.iter().map(|m| m.size.width).collect();
        assert_eq!(widths, [1920, 2560, 1280]);
        assert!(large_modes.iter().all(|m| m.bit_depth == 30));

        let mut boundary_eq = [100, 90, 80, 70, 60, 50, 40, 30];
        let mut boundary_gt = [100, 90, 80, 70, 60, 50, 40, 30, 999];
        assert_eq!(boundary_eq.len(), MODE_SORT_THRESHOLD);
        assert_eq!(boundary_gt.len(), MODE_SORT_THRESHOLD + 1);
        assert_eq!(
            collect_output_video_modes(&resources, &mut boundary_eq, 24),
            collect_output_video_modes(&resources, &mut boundary_gt, 24),
        );
    }
}
