//! macOS `NSScreen` and CoreGraphics `CGDirectDisplayID` monitor enumeration and coordinate flip.

#![allow(unsafe_code)]

use std::ptr;

use objc2::MainThreadMarker;
use objc2::rc::{Retained, autoreleasepool};
use objc2_app_kit::NSScreen;
use objc2_core_foundation::{CFRetained, CFUUID};
use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayMode,
    CGDisplayModelNumber, CGDisplayPixelsHigh, CGDisplayPixelsWide, CGError,
    CGGetActiveDisplayList, CGMainDisplayID,
};
use objc2_foundation::{NSNumber, NSPoint, NSRect, ns_string};

use super::{ffi, run_on_main};
use crate::dpi::{LogicalPosition, PhysicalSize};
use crate::monitor::{MonitorHandle, MonitorInfo, MonitorNativeId};

/// Enumerates all active macOS displays without panicking on transient/invalid display IDs.
pub(crate) fn available_monitors() -> Vec<MonitorHandle> {
    let mut count = 0u32;
    // SAFETY: Querying active display count with a null buffer and valid `count` out-pointer.
    let status = unsafe { CGGetActiveDisplayList(0, ptr::null_mut(), &mut count) };
    if status != CGError::Success || count == 0 {
        return Vec::new();
    }
    let mut displays = vec![0 as CGDirectDisplayID; count as usize];
    // SAFETY: `displays` has capacity `count` for `CGGetActiveDisplayList`.
    let status = unsafe { CGGetActiveDisplayList(count, displays.as_mut_ptr(), &mut count) };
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
    let display_id = CGMainDisplayID();
    if display_id == 0 {
        return None;
    }
    monitor_from_display_id(display_id)
}

/// Builds a [`MonitorHandle`] for a live `NSScreen`, returning `None` if its display ID is invalid.
pub(crate) fn monitor_for_screen(screen: &NSScreen) -> Option<MonitorHandle> {
    let display_id = get_display_id(screen)?;
    let scale_factor = screen.backingScaleFactor();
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
    let resolved_id = unsafe { ffi::CGDisplayGetDisplayIDFromUUID(&uuid) };
    if resolved_id == 0 {
        return None;
    }

    let scale_factor = known_scale.unwrap_or_else(|| {
        run_on_main(move |mtm| {
            ns_screen_for_display_id(resolved_id, mtm)
                .map_or(1.0, |screen| screen.backingScaleFactor())
        })
    });
    let scale_factor = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };

    let width = CGDisplayPixelsWide(resolved_id) as f64;
    let height = CGDisplayPixelsHigh(resolved_id) as f64;
    let size = PhysicalSize::from_logical::<_, f64>((width, height), scale_factor);

    let bounds = CGDisplayBounds(resolved_id);
    let position = LogicalPosition::new(bounds.origin.x, bounds.origin.y).to_physical(scale_factor);
    let refresh_rate_millihertz = refresh_rate_millihertz(resolved_id);
    let model = CGDisplayModelNumber(resolved_id);

    Some(MonitorHandle::new(MonitorInfo {
        name: Some(format!("Monitor #{model}")),
        size,
        position,
        scale_factor,
        refresh_rate_millihertz,
        native_id: MonitorNativeId::MacOS { display_id: resolved_id },
        video_modes: Vec::new(),
    }))
}

fn display_uuid(display_id: CGDirectDisplayID) -> Option<CFRetained<CFUUID>> {
    // SAFETY: `CGDisplayCreateUUIDFromDisplayID` returns a +1 owned `CFUUID` or NULL.
    let ptr = unsafe { ffi::CGDisplayCreateUUIDFromDisplayID(display_id) }?;
    // SAFETY: Taking ownership of the +1 CoreFoundation object returned above.
    Some(unsafe { CFRetained::from_raw(ptr) })
}

fn refresh_rate_millihertz(display_id: CGDirectDisplayID) -> Option<u32> {
    let mode = CGDisplayCopyDisplayMode(display_id);
    let rate = CGDisplayMode::refresh_rate(mode.as_deref());
    if rate > 0.0 {
        return Some((rate * 1000.0).round() as u32);
    }

    // Fall back to `CVDisplayLink` nominal refresh period for built-in/ProMotion displays where
    // `CGDisplayModeGetRefreshRate` returns 0.0.
    // SAFETY: `display_link` is initialized by `CVDisplayLinkCreateWithCGDisplay` on success and
    // released unconditionally via `CVDisplayLinkRelease`.
    unsafe {
        let mut display_link = ptr::null_mut();
        if ffi::CVDisplayLinkCreateWithCGDisplay(display_id, &mut display_link)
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
    mtm: MainThreadMarker,
) -> Option<Retained<NSScreen>> {
    let target_uuid = display_uuid(display_id).map(|u| uuid_bytes(&u));
    NSScreen::screens(mtm).into_iter().find(|screen| {
        let Some(other_id) = get_display_id(screen) else {
            return false;
        };
        if other_id == display_id {
            return true;
        }
        match (target_uuid, display_uuid(other_id)) {
            (Some(a), Some(b)) => a == uuid_bytes(&b),
            _ => false,
        }
    })
}

fn uuid_bytes(uuid: &CFUUID) -> [u8; 16] {
    let b = uuid.uuid_bytes();
    [
        b.byte0, b.byte1, b.byte2, b.byte3, b.byte4, b.byte5, b.byte6, b.byte7, b.byte8, b.byte9,
        b.byte10, b.byte11, b.byte12, b.byte13, b.byte14, b.byte15,
    ]
}

/// Extracts the `CGDirectDisplayID` from an `NSScreen`'s `deviceDescription["NSScreenNumber"]`.
pub(crate) fn get_display_id(screen: &NSScreen) -> Option<CGDirectDisplayID> {
    autoreleasepool(|_| {
        let desc = screen.deviceDescription();
        let obj = desc.objectForKey(ns_string!("NSScreenNumber"))?;
        let num = obj.downcast::<NSNumber>().ok()?;
        let id = num.as_u32();
        (id != 0).then_some(id)
    })
}

/// Symmetric conversion between AppKit bottom-left screen coordinates and top-left screen
/// coordinates relative to the main display (`CGMainDisplayID`).
pub(crate) fn flip_window_screen_coordinates(frame: NSRect) -> NSPoint {
    let main_screen_height = CGDisplayBounds(CGMainDisplayID()).size.height;
    let y = main_screen_height - frame.size.height - frame.origin.y;
    NSPoint::new(frame.origin.x, y)
}