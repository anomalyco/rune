//! macOS `NSScreen` and CoreGraphics `CGDirectDisplayID` monitor and video-mode enumeration.

#![allow(unsafe_code)]

use std::ptr;

use rune_objc::app_kit::NSScreen;
use rune_objc::core_graphics::{
    CGDirectDisplayID, CGDisplayBounds, CGDisplayMode, CGDisplayModelNumber, CGDisplayPixelsHigh,
    CGDisplayPixelsWide, CGError, CGGetActiveDisplayList, CGMainDisplayID,
    copy_all_display_modes, copy_display_mode,
};
use rune_objc::foundation::NSNumber;
use rune_objc::{CfRef, NSPoint, NSRect, NSString, Retained, autoreleasepool, class};

use super::objc::down_ref;
use super::{MainThreadMarker, ffi, run_on_main};
use crate::dpi::{LogicalPosition, PhysicalSize};
use crate::monitor::{MonitorHandle, MonitorInfo, MonitorNativeId, VideoModeInfo};

const IO_32_BIT_DIRECT_PIXELS: &str = "--------RRRRRRRRGGGGGGGGBBBBBBBB";
const IO_16_BIT_DIRECT_PIXELS: &str = "-RRRRRGGGGGBBBBB";
const K_IO_30_BIT_DIRECT_PIXELS: &str = "--RRRRRRRRRRGGGGGGGGGGBBBBBBBBBB";

/// Enumerates all active macOS displays without panicking on transient/invalid display IDs.
pub(crate) fn available_monitors() -> Vec<MonitorHandle> {
    let mut count = 0u32;
    // SAFETY: Querying active display count with a null buffer and valid `count` out-pointer.
    let status = unsafe { CGGetActiveDisplayList(0, ptr::null_mut(), &raw mut count) };
    if status != CGError::Success || count == 0 {
        return Vec::new();
    }
    let mut displays = vec![0 as CGDirectDisplayID; count as usize];
    // SAFETY: `displays` has capacity `count` for `CGGetActiveDisplayList`.
    let status = unsafe { CGGetActiveDisplayList(count, displays.as_mut_ptr(), &raw mut count) };
    if status != CGError::Success {
        return Vec::new();
    }
    displays.truncate(count as usize);

    let mut monitors = Vec::with_capacity(displays.len());
    for display_id in displays {
        if let Some(monitor) = monitor_from_display_id(display_id) {
            monitors.push(monitor);
        }
    }
    monitors
}

/// Returns the macOS primary display, or `None` when no active display exists.
pub(crate) fn primary_monitor() -> Option<MonitorHandle> {
    // SAFETY: `CGMainDisplayID` is a stateless CoreGraphics query.
    let display_id = unsafe { CGMainDisplayID() };
    if display_id == 0 {
        return None;
    }
    monitor_from_display_id(display_id)
}

/// Builds a [`MonitorHandle`] for a live `NSScreen`, returning `None` if its display ID is invalid.
pub(crate) fn monitor_for_screen(screen: &NSScreen) -> Option<MonitorHandle> {
    let display_id = get_display_id(screen)?;
    let scale_factor = screen.backing_scale_factor();
    monitor_from_display_id_with_scale(display_id, Some(scale_factor))
}

/// Builds a [`MonitorHandle`] for `display_id`, validating via `CGDisplayCreateUUIDFromDisplayID`.
pub(crate) fn monitor_from_display_id(display_id: CGDirectDisplayID) -> Option<MonitorHandle> {
    monitor_from_display_id_with_scale(display_id, None)
}

fn monitor_from_display_id_with_scale(
    display_id: CGDirectDisplayID,
    known_scale: Option<f64>,
) -> Option<MonitorHandle> {
    if display_id == 0 {
        return None;
    }
    let uuid = display_uuid(display_id)?;
    // SAFETY: `uuid` is a valid retained `CFUUID` returned by CoreGraphics.
    let resolved_id = unsafe { ffi::CGDisplayGetDisplayIDFromUUID(uuid.as_ptr()) };
    if resolved_id == 0 {
        return None;
    }

    let scale_factor = known_scale.unwrap_or_else(|| {
        run_on_main(move |mtm| {
            ns_screen_for_display_id(resolved_id, mtm)
                .map_or(1.0, |screen| screen.backing_scale_factor())
        })
    });
    let scale_factor = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };

    // SAFETY: `resolved_id` is a validated `CGDirectDisplayID`.
    let (width, height, bounds, model) = unsafe {
        (
            CGDisplayPixelsWide(resolved_id) as f64,
            CGDisplayPixelsHigh(resolved_id) as f64,
            CGDisplayBounds(resolved_id),
            CGDisplayModelNumber(resolved_id),
        )
    };
    let size = PhysicalSize::from_logical::<_, f64>((width, height), scale_factor);
    let position = LogicalPosition::new(bounds.origin.x, bounds.origin.y).to_physical(scale_factor);
    let refresh_rate_millihertz = refresh_rate_millihertz(resolved_id);
    let base = MonitorInfo {
        name: Some(format!("Monitor #{model}")),
        size,
        position,
        scale_factor,
        refresh_rate_millihertz,
        native_id: MonitorNativeId::MacOS { display_id: resolved_id },
        video_modes: Vec::new(),
    };
    Some(MonitorHandle::with_lazy_video_modes(base, load_macos_video_modes))
}

fn load_macos_video_modes(info: &MonitorInfo) -> Vec<VideoModeInfo> {
    let MonitorNativeId::MacOS { display_id } = &info.native_id else {
        return Vec::new();
    };
    if *display_id == 0 {
        return Vec::new();
    }
    enumerate_video_modes(*display_id, info.refresh_rate_millihertz.unwrap_or(0))
}

fn display_mode_to_info(mode: &CGDisplayMode, fallback_refresh_mhz: u32) -> Option<VideoModeInfo> {
    let cg_hz = mode.refresh_rate();
    let refresh_rate_millihertz = if cg_hz > 0.0 {
        (cg_hz * 1000.0).round() as u32
    } else {
        fallback_refresh_mhz
    };

    let encoding = mode.pixel_encoding().map(|s| s.to_string_utf8()).unwrap_or_default();
    let bit_depth = if encoding.eq_ignore_ascii_case(IO_32_BIT_DIRECT_PIXELS) {
        32
    } else if encoding.eq_ignore_ascii_case(K_IO_30_BIT_DIRECT_PIXELS) {
        30
    } else if encoding.eq_ignore_ascii_case(IO_16_BIT_DIRECT_PIXELS) {
        16
    } else {
        return None;
    };

    let width = u32::try_from(mode.pixel_width()).ok()?;
    let height = u32::try_from(mode.pixel_height()).ok()?;
    Some(VideoModeInfo {
        size: PhysicalSize::new(width, height),
        bit_depth,
        refresh_rate_millihertz,
    })
}

fn copy_native_display_modes(display_id: CGDirectDisplayID) -> Vec<CfRef<CGDisplayMode>> {
    // SAFETY: Passing `None` options returns all modes as an owned `CFArray` of `CGDisplayModeRef`.
    let array = unsafe { copy_all_display_modes(display_id, None) };
    let Some(array) = array else {
        return Vec::new();
    };
    let count = array.len();
    let mut modes = Vec::with_capacity(count);
    for i in 0..count {
        if let Some(raw) = array.get_raw(i) {
            // SAFETY: Entries of `CGDisplayCopyAllDisplayModes` are live `CGDisplayModeRef`s while
            // `array` stays alive.
            let retained = unsafe { CfRef::from_get_rule(raw.cast::<CGDisplayMode>()) };
            if let Some(mode) = retained {
                modes.push(mode);
            }
        }
    }
    modes
}

fn enumerate_video_modes(
    display_id: CGDirectDisplayID,
    fallback_refresh_mhz: u32,
) -> Vec<VideoModeInfo> {
    copy_native_display_modes(display_id)
        .into_iter()
        .filter_map(|mode| display_mode_to_info(&mode, fallback_refresh_mhz))
        .collect()
}

/// Resolves a pure-data [`VideoModeInfo`] back to a live `CfRef<CGDisplayMode>` on
/// `display_id` for `CGDisplaySetDisplayMode`.
pub(crate) fn find_native_display_mode(
    display_id: CGDirectDisplayID,
    target: VideoModeInfo,
) -> Option<CfRef<CGDisplayMode>> {
    let fallback_refresh = refresh_rate_millihertz(display_id).unwrap_or(0);
    copy_native_display_modes(display_id)
        .into_iter()
        .find(|mode| display_mode_to_info(mode, fallback_refresh) == Some(target))
}

fn display_uuid(display_id: CGDirectDisplayID) -> Option<CfRef<ffi::CFUUID>> {
    // SAFETY: `CGDisplayCreateUUIDFromDisplayID` returns a `+1` owned `CFUUIDRef` or null.
    let ptr = unsafe { ffi::CGDisplayCreateUUIDFromDisplayID(display_id) };
    // SAFETY: Adopts the `+1` CoreFoundation object returned above (or returns `None` if null).
    unsafe { CfRef::from_create_rule(ptr) }
}

fn refresh_rate_millihertz(display_id: CGDirectDisplayID) -> Option<u32> {
    let rate = copy_display_mode(display_id).map_or(0.0, |mode| mode.refresh_rate());
    if rate > 0.0 {
        return Some((rate * 1000.0).round() as u32);
    }

    // Fall back to `CVDisplayLink` nominal refresh period for built-in/ProMotion displays where
    // `CGDisplayModeGetRefreshRate` returns 0.0.
    // SAFETY: `display_link` is initialized by `CVDisplayLinkCreateWithCGDisplay` on success and
    // released unconditionally via `CVDisplayLinkRelease`.
    unsafe {
        let mut display_link = ptr::null_mut();
        if ffi::CVDisplayLinkCreateWithCGDisplay(display_id, &raw mut display_link)
            != ffi::K_CV_RETURN_SUCCESS
            || display_link.is_null()
        {
            return None;
        }
        let time = ffi::CVDisplayLinkGetNominalOutputVideoRefreshPeriod(display_link);
        ffi::CVDisplayLinkRelease(display_link);

        if time.flags & ffi::K_CV_TIME_IS_INDEFINITE != 0 {
            return None;
        }
        i64::from(time.time_scale)
            .checked_div(time.time_value)
            .and_then(|hz| u32::try_from(hz.saturating_mul(1000)).ok())
    }
}

/// Finds the live `NSScreen` matching `display_id` (by UUID when available, falling back to ID).
pub(crate) fn ns_screen_for_display_id(
    display_id: CGDirectDisplayID,
    _mtm: MainThreadMarker,
) -> Option<Retained<NSScreen>> {
    let target_uuid = display_uuid(display_id).map(|u| uuid_bytes(&u));
    // SAFETY: `_mtm` proves main-thread execution; every element of `NSScreen.screens` is an
    // `NSScreen`.
    let screens = unsafe { NSScreen::screens() };
    (0..screens.count()).find_map(|i| {
        let obj = screens.object_at_index(i)?;
        // SAFETY: `NSScreen.screens` contains `NSScreen` instances.
        let screen = unsafe { obj.cast::<NSScreen>() };
        let other_id = get_display_id(&screen)?;
        if other_id == display_id {
            return Some(screen);
        }
        match (target_uuid, display_uuid(other_id)) {
            (Some(a), Some(b)) if a == uuid_bytes(&b) => Some(screen),
            _ => None,
        }
    })
}

fn uuid_bytes(uuid: &ffi::CFUUID) -> [u8; 16] {
    // SAFETY: `uuid` is a valid live `CFUUID`.
    let b = unsafe { ffi::CFUUIDGetUUIDBytes(ptr::from_ref(uuid)) };
    [
        b.byte0, b.byte1, b.byte2, b.byte3, b.byte4, b.byte5, b.byte6, b.byte7, b.byte8, b.byte9,
        b.byte10, b.byte11, b.byte12, b.byte13, b.byte14, b.byte15,
    ]
}

/// Extracts the `CGDirectDisplayID` from an `NSScreen`'s `deviceDescription["NSScreenNumber"]`.
pub(crate) fn get_display_id(screen: &NSScreen) -> Option<CGDirectDisplayID> {
    autoreleasepool(|| {
        let desc = screen.device_description();
        let obj = desc.object_for_str_key(&NSString::from_str("NSScreenNumber"))?;
        let num = down_ref::<NSNumber>(&obj, class!(NSNumber))?;
        let id = num.unsigned_int_value();
        (id != 0).then_some(id)
    })
}

/// Symmetric conversion between AppKit bottom-left screen coordinates and top-left screen
/// coordinates relative to the main display (`CGMainDisplayID`).
pub(crate) fn flip_window_screen_coordinates(frame: NSRect) -> NSPoint {
    // SAFETY: Stateless CoreGraphics queries on the main display.
    let main_screen_height = unsafe { CGDisplayBounds(CGMainDisplayID()).size.height };
    let y = main_screen_height - frame.size.height - frame.origin.y;
    NSPoint::new(frame.origin.x, y)
}
