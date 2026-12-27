//! Windows native touch capability and pointer-source classification for `Cx::touch_controls`
//! and `Cx::hover_none`.
//!
//! Combines two Win32 signals:
//! 1. **System tablet posture** (`SM_MAXIMUMTOUCHES`, `SM_DIGITIZER`, `SM_CONVERTIBLESLATEMODE`,
//!    `SM_MOUSEPRESENT`): refreshed via `RuneWndProc`'s unified `WM_SETTINGCHANGE` hook.
//! 2. **Live & buffered Win32 pointer telemetry** captured natively inside `RuneWndProc` and
//!    carried per event (`Win32PointerSample`, matched by `pointer_id`), plus legacy
//!    `GetMessageExtraInfo()` `MI_WP_SIGNATURE` promotion detection.

#![allow(unsafe_code)]

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_win32::Win32::Foundation::HWND;
use rune_win32::Win32::UI::WindowsAndMessaging::{
    GetMessageExtraInfo, GetSystemMetrics, NID_EXTERNAL_TOUCH, NID_INTEGRATED_TOUCH, NID_READY,
    POINTER_INPUT_TYPE, SM_CONVERTIBLESLATEMODE, SM_DIGITIZER, SM_MAXIMUMTOUCHES, SM_MOUSEPRESENT,
};
use winit::platform::windows::{Win32PenInfo, Win32PointerSample, Win32TouchInfo};

use crate::runtime::PrimaryPointer;

/// Bumped whenever a window receives `WM_SETTINGCHANGE` for `ConvertibleSlateMode` or
/// `UserInteractionMode`, so redraws only re-query `GetSystemMetrics` after a real posture change.
static TABLET_SETTING_GEN: AtomicU64 = AtomicU64::new(0);

/// Snapshot of Win32 system metrics relevant to primary touch posture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct SystemTouchMetrics {
    pub max_touches: i32,
    pub digitizer: u32,
    pub slate_mode: i32,
    pub mouse_present: i32,
}

/// Whether a ready touch digitizer (integrated or external) is available.
#[doc(hidden)] pub const fn has_touch_digitizer(m: SystemTouchMetrics) -> bool {
    const TOUCH_MASK: u32 = NID_INTEGRATED_TOUCH | NID_EXTERNAL_TOUCH;
    m.max_touches > 0 && (m.digitizer & NID_READY) != 0 && (m.digitizer & TOUCH_MASK) != 0
}

/// Whether Windows is in a touch-first posture (ready touch digitizer AND either convertible
/// slate/tablet mode or no mouse installed).
#[doc(hidden)] pub const fn is_tablet_posture(m: SystemTouchMetrics) -> bool {
    has_touch_digitizer(m) && (m.slate_mode == 0 || m.mouse_present == 0)
}

/// Queries live Win32 touch/posture system metrics.
#[doc(hidden)] pub fn read_system_metrics() -> SystemTouchMetrics {
    // SAFETY: `GetSystemMetrics` is a pure Win32 query taking documented metric constants.
    unsafe {
        SystemTouchMetrics {
            max_touches: GetSystemMetrics(SM_MAXIMUMTOUCHES),
            digitizer: GetSystemMetrics(SM_DIGITIZER) as u32,
            slate_mode: GetSystemMetrics(SM_CONVERTIBLESLATEMODE),
            mouse_present: GetSystemMetrics(SM_MOUSEPRESENT),
        }
    }
}

/// Maximum UTF-16 code units in Win32 `POINTER_DEVICE_INFO::productString` (`winuser.h`).
#[doc(hidden)] pub const POINTER_DEVICE_PRODUCT_STRING_MAX: usize = 520;

/// Win32 `POINTER_DEVICE_TYPE_TOUCH` (`winuser.h`).
#[doc(hidden)] pub const POINTER_DEVICE_TYPE_TOUCH: i32 = 3;

/// ABI-matched mirror of Win32 `POINTER_DEVICE_INFO` (`winuser.h`) for `GetPointerDevices`.
#[repr(C)]
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct PointerDeviceInfo {
    pub display_orientation: u32,
    pub device: *mut std::ffi::c_void,
    pub pointer_device_type: i32,
    pub monitor: *mut std::ffi::c_void,
    pub starting_cursor_id: u32,
    pub max_active_contacts: u16,
    pub product_string: [u16; POINTER_DEVICE_PRODUCT_STRING_MAX],
}

impl Default for PointerDeviceInfo {
    fn default() -> Self {
        Self {
            display_orientation: 0,
            device: std::ptr::null_mut(),
            pointer_device_type: 0,
            monitor: std::ptr::null_mut(),
            starting_cursor_id: 0,
            max_active_contacts: 0,
            product_string: [0; POINTER_DEVICE_PRODUCT_STRING_MAX],
        }
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<PointerDeviceInfo>() == 1080);
    assert!(std::mem::align_of::<PointerDeviceInfo>() == 8);
    assert!(std::mem::offset_of!(PointerDeviceInfo, display_orientation) == 0);
    assert!(std::mem::offset_of!(PointerDeviceInfo, device) == 8);
    assert!(std::mem::offset_of!(PointerDeviceInfo, pointer_device_type) == 16);
    assert!(std::mem::offset_of!(PointerDeviceInfo, monitor) == 24);
    assert!(std::mem::offset_of!(PointerDeviceInfo, starting_cursor_id) == 32);
    assert!(std::mem::offset_of!(PointerDeviceInfo, max_active_contacts) == 36);
    assert!(std::mem::offset_of!(PointerDeviceInfo, product_string) == 38);
};

#[cfg(target_pointer_width = "32")]
const _: () = {
    assert!(std::mem::size_of::<PointerDeviceInfo>() == 1064);
    assert!(std::mem::align_of::<PointerDeviceInfo>() == 4);
    assert!(std::mem::offset_of!(PointerDeviceInfo, display_orientation) == 0);
    assert!(std::mem::offset_of!(PointerDeviceInfo, device) == 4);
    assert!(std::mem::offset_of!(PointerDeviceInfo, pointer_device_type) == 8);
    assert!(std::mem::offset_of!(PointerDeviceInfo, monitor) == 12);
    assert!(std::mem::offset_of!(PointerDeviceInfo, starting_cursor_id) == 16);
    assert!(std::mem::offset_of!(PointerDeviceInfo, max_active_contacts) == 20);
    assert!(std::mem::offset_of!(PointerDeviceInfo, product_string) == 22);
};

fn utf16_eq_ignore_ascii_case(units: &[u16], ascii: &[u8]) -> bool {
    units.len() == ascii.len()
        && units
            .iter()
            .zip(ascii)
            .all(|(&u, &b)| u8::try_from(u).is_ok_and(|c| c.eq_ignore_ascii_case(&b)))
}

/// Whether a NUL-terminated UTF-16 `POINTER_DEVICE_INFO::productString` names Windows'
/// injection-only virtual digitizer (`\??\VIRTUAL_DIGITIZER` or `\\?\VIRTUAL_DIGITIZER`,
/// ASCII case-insensitive). Empty product strings (`iProduct == 0` panels) return `false`.
#[doc(hidden)] pub fn is_virtual_digitizer_product(product_utf16: &[u16]) -> bool {
    let end = product_utf16.iter().position(|&u| u == 0).unwrap_or(product_utf16.len());
    let units = &product_utf16[..end];
    utf16_eq_ignore_ascii_case(units, br"\??\VIRTUAL_DIGITIZER")
        || utf16_eq_ignore_ascii_case(units, br"\\?\VIRTUAL_DIGITIZER")
}

/// Whether `devices` reports at least one `POINTER_DEVICE_TYPE_TOUCH` entry and every such entry
/// is an injection-only virtual digitizer.
#[doc(hidden)] pub fn has_only_virtual_touch_devices(devices: &[PointerDeviceInfo]) -> bool {
    let mut saw_touch = false;
    for device in devices {
        if device.pointer_device_type != POINTER_DEVICE_TYPE_TOUCH {
            continue;
        }
        saw_touch = true;
        if !is_virtual_digitizer_product(&device.product_string) {
            return false;
        }
    }
    saw_touch
}

/// Evaluates tablet posture using `GetSystemMetrics` and, when available, `GetPointerDevices`.
///
/// Short-circuits to `false` when `!is_tablet_posture(m)`. When `devices` is `None` (the API is
/// unavailable or failed) or lists no touch devices, the metrics result is preserved.
#[doc(hidden)] pub fn is_tablet_posture_with_devices(
    m: SystemTouchMetrics,
    devices: Option<&[PointerDeviceInfo]>,
) -> bool {
    if !is_tablet_posture(m) {
        return false;
    }
    !devices.is_some_and(has_only_virtual_touch_devices)
}

/// Queries `user32!GetPointerDevices` dynamically, returning `None` if unavailable or on failure.
fn query_pointer_devices() -> Option<Vec<PointerDeviceInfo>> {
    type GetPointerDevicesFn =
        unsafe extern "system" fn(*mut u32, *mut PointerDeviceInfo) -> i32;
    const MAX_POINTER_DEVICES: u32 = 1024;
    static FN: OnceLock<Option<GetPointerDevicesFn>> = OnceLock::new();
    let f = (*FN.get_or_init(|| {
        load_user32_proc(c"GetPointerDevices").map(|p| {
            // SAFETY: `GetPointerDevices` has signature
            // `BOOL GetPointerDevices(UINT32 *, POINTER_DEVICE_INFO *)`.
            unsafe {
                std::mem::transmute::<unsafe extern "system" fn() -> isize, GetPointerDevicesFn>(p)
            }
        })
    }))?;
    let mut count: u32 = 0;
    // SAFETY: `count` is a valid, aligned out-parameter and a null buffer queries only the count.
    let count_ok = unsafe { f(&mut count, std::ptr::null_mut()) };
    if count_ok == 0 || count > MAX_POINTER_DEVICES {
        return None;
    }
    if count == 0 {
        return Some(Vec::new());
    }
    let mut devices = vec![PointerDeviceInfo::default(); count as usize];
    // SAFETY: `count` equals `devices.len()`, and `devices` provides writable, aligned storage
    // for `count` `POINTER_DEVICE_INFO` entries.
    let read_ok = unsafe { f(&mut count, devices.as_mut_ptr()) };
    if read_ok == 0 {
        return None;
    }
    devices.truncate(count as usize);
    Some(devices)
}

/// Whether the live Windows host is currently in a touch-first tablet posture.
///
/// Injection-only virtual digitizers (registered by remote-desktop, streaming, or emulation tools)
/// make `GetSystemMetrics` report ready touch hardware on non-touch desktops, so they are filtered
/// out via `GetPointerDevices` when the metrics indicate tablet posture. Live `WM_POINTER*` input
/// still switches the active pointer modality directly.
#[doc(hidden)] pub fn system_tablet_mode() -> bool {
    let metrics = read_system_metrics();
    if !is_tablet_posture(metrics) {
        return false;
    }
    let devices = query_pointer_devices();
    is_tablet_posture_with_devices(metrics, devices.as_deref())
}

/// Current `WM_SETTINGCHANGE` generation for tablet/slate-mode transitions.
#[inline]
#[doc(hidden)] pub fn setting_generation() -> u64 {
    TABLET_SETTING_GEN.load(Ordering::Acquire)
}

/// Source of a legacy Windows mouse message as encoded in `GetMessageExtraInfo()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PromotedSource {
    Mouse,
    Pen,
    Touch,
}

/// Classifies a raw `GetMessageExtraInfo()` value into mouse, pen-promoted, or touch-promoted.
#[doc(hidden)] pub const fn classify_extra_info(info: usize) -> PromotedSource {
    const MI_WP_SIGNATURE: u32 = 0xFF51_5700;
    const SIGNATURE_MASK: u32 = 0xFFFF_FF00;
    const TOUCH_BIT: u32 = 0x0000_0080;
    let low = info as u32;
    if low & SIGNATURE_MASK != MI_WP_SIGNATURE {
        PromotedSource::Mouse
    } else if low & TOUCH_BIT != 0 {
        PromotedSource::Touch
    } else {
        PromotedSource::Pen
    }
}

/// Source of the legacy mouse message currently being handled on this thread.
#[doc(hidden)] pub fn current_promoted_source() -> PromotedSource {
    // SAFETY: reads the calling thread's current message extra info; no pointers involved.
    classify_extra_info(unsafe { GetMessageExtraInfo() } as usize)
}

/// Whether a `WM_SETTINGCHANGE` area string announces a tablet/slate posture change.
#[doc(hidden)] pub fn is_tablet_setting_change_area(area: Option<&str>) -> bool {
    matches!(
        area,
        Some(s) if s.eq_ignore_ascii_case("ConvertibleSlateMode")
            || s.eq_ignore_ascii_case("UserInteractionMode")
    )
}

/// Handles tablet-posture and locale `WM_SETTINGCHANGE` notifications from `RuneWndProc`.
#[doc(hidden)] pub fn on_wm_setting_change(hwnd: HWND, area_utf16: Option<&[u16]>) {
    let area = area_utf16.map(String::from_utf16_lossy);
    if is_tablet_setting_change_area(area.as_deref()) {
        TABLET_SETTING_GEN.fetch_add(1, Ordering::Release);
        super::paint_wake::request_internal_paint(hwnd);
    } else if crate::platform::languages::is_locale_setting_change_area(area.as_deref()) {
        crate::platform::languages::notify_setting_change();
        crate::platform::hour_cycle::notify_setting_change();
        super::paint_wake::request_internal_paint(hwnd);
    }
}

/// Win32 `POINTER_PEN_INFO::penFlags` bitmask constants (`winuser.h`).
#[doc(hidden)] pub const PEN_FLAG_BARREL: u32 = 0x0001;
#[doc(hidden)] pub const PEN_FLAG_INVERTED: u32 = 0x0002;
#[doc(hidden)] pub const PEN_FLAG_ERASER: u32 = 0x0004;

/// Win32 `POINTER_PEN_INFO::penMask` validity bitmask constants (`winuser.h`).
#[doc(hidden)] pub const PEN_MASK_PRESSURE: u32 = 0x0001;
#[doc(hidden)] pub const PEN_MASK_ROTATION: u32 = 0x0002;
#[doc(hidden)] pub const PEN_MASK_TILT_X: u32 = 0x0004;
#[doc(hidden)] pub const PEN_MASK_TILT_Y: u32 = 0x0008;

/// Win32 `POINTER_TOUCH_INFO::touchMask` validity bitmask constants (`winuser.h`).
#[doc(hidden)] pub const TOUCH_MASK_CONTACTAREA: u32 = 0x0001;
#[doc(hidden)] pub const TOUCH_MASK_PRESSURE: u32 = 0x0004;

/// Maximum raw `pressure` value reported by Win32 `POINTER_PEN_INFO` and `POINTER_TOUCH_INFO`.
const WIN32_MAX_PRESSURE: f32 = 1024.0;

/// Pure-data projection of Win32 `POINTER_PEN_INFO` for telemetry conversion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct RawPenInfo {
    pub pointer_id: u32,
    pub pen_flags: u32,
    pub pen_mask: u32,
    pub pressure: u32,
    pub rotation: u32,
    pub tilt_x: i32,
    pub tilt_y: i32,
}

/// Pure-data projection of Win32 `POINTER_TOUCH_INFO` for telemetry conversion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct RawTouchInfo {
    pub pointer_id: u32,
    pub touch_mask: u32,
    pub contact_width_px: i32,
    pub contact_height_px: i32,
    pub pressure: u32,
}

impl From<Win32PenInfo> for RawPenInfo {
    fn from(info: Win32PenInfo) -> Self {
        Self {
            pointer_id: info.pointer_id,
            pen_flags: info.pen_flags,
            pen_mask: info.pen_mask,
            pressure: info.pressure,
            rotation: info.rotation,
            tilt_x: info.tilt_x,
            tilt_y: info.tilt_y,
        }
    }
}

impl From<Win32TouchInfo> for RawTouchInfo {
    fn from(info: Win32TouchInfo) -> Self {
        Self {
            pointer_id: info.pointer_id,
            touch_mask: info.touch_mask,
            contact_width_px: info.contact_width_px,
            contact_height_px: info.contact_height_px,
            pressure: info.pressure,
        }
    }
}

/// Converts a Win32 [`RawPenInfo`] sample (plus optional fallback pressure) into
/// [`crate::el::PointerTelemetry`] with [`crate::PointerKind::Pen`].
#[doc(hidden)] pub fn pen_info_to_telemetry(
    info: RawPenInfo,
    fallback_pressure: Option<f32>,
) -> crate::el::PointerTelemetry {
    let mut metrics = crate::PointerMetrics::new()
        .with_barrel((info.pen_flags & PEN_FLAG_BARREL) != 0)
        .with_eraser((info.pen_flags & (PEN_FLAG_ERASER | PEN_FLAG_INVERTED)) != 0);
    if (info.pen_mask & PEN_MASK_PRESSURE) != 0 {
        metrics = metrics.with_pressure(info.pressure as f32 / WIN32_MAX_PRESSURE);
    } else if let Some(p) = fallback_pressure {
        metrics = metrics.with_pressure(p);
    }
    let tx = if (info.pen_mask & PEN_MASK_TILT_X) != 0 { info.tilt_x as f32 } else { 0.0 };
    let ty = if (info.pen_mask & PEN_MASK_TILT_Y) != 0 { info.tilt_y as f32 } else { 0.0 };
    metrics = metrics.with_tilt(tx, ty);
    if (info.pen_mask & PEN_MASK_ROTATION) != 0 {
        metrics = metrics.with_twist(info.rotation as f32);
    }
    crate::el::PointerTelemetry::pen(u64::from(info.pointer_id), Some(metrics)).sanitized()
}

/// Converts a Win32 [`RawTouchInfo`] sample (plus optional fallback pressure) into
/// [`crate::el::PointerTelemetry`] with [`crate::PointerKind::Touch`], converting physical
/// `rcContact` pixels into logical view points via `input_scale`.
#[doc(hidden)] pub fn touch_info_to_telemetry(
    info: RawTouchInfo,
    fallback_pressure: Option<f32>,
    input_scale: f32,
) -> crate::el::PointerTelemetry {
    let mut metrics = crate::PointerMetrics::new();
    if (info.touch_mask & TOUCH_MASK_PRESSURE) != 0 {
        metrics = metrics.with_pressure(info.pressure as f32 / WIN32_MAX_PRESSURE);
    } else if let Some(p) = fallback_pressure {
        metrics = metrics.with_pressure(p);
    }
    if (info.touch_mask & TOUCH_MASK_CONTACTAREA) != 0
        && info.contact_width_px > 0
        && info.contact_height_px > 0
    {
        metrics = metrics
            .with_contact_size(info.contact_width_px as f32, info.contact_height_px as f32)
            .div_contact_size(input_scale);
    }
    let metrics = (!metrics.is_empty()).then_some(metrics);
    crate::el::PointerTelemetry::touch(u64::from(info.pointer_id), metrics).sanitized()
}

fn load_user32_proc(name: &std::ffi::CStr) -> Option<unsafe extern "system" fn() -> isize> {
    use rune_win32::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    const USER32: [u16; 11] = [
        b'u' as u16, b's' as u16, b'e' as u16, b'r' as u16, b'3' as u16,
        b'2' as u16, b'.' as u16, b'd' as u16, b'l' as u16, b'l' as u16, 0,
    ];
    // SAFETY: `user32.dll` is already loaded in every Win32 GUI process and `name` is NUL-terminated.
    unsafe {
        let m = GetModuleHandleW(USER32.as_ptr());
        if m.is_null() { return None; }
        GetProcAddress(m, name.as_ptr().cast())
    }
}

/// Queries `user32!GetPointerType` for `DirectManipulation::DM_POINTERHITTEST`.
#[doc(hidden)] pub fn query_pointer_type(pointer_id: u32) -> Option<POINTER_INPUT_TYPE> {
    type GetPointerTypeFn = unsafe extern "system" fn(u32, *mut POINTER_INPUT_TYPE) -> i32;
    static FN: OnceLock<Option<GetPointerTypeFn>> = OnceLock::new();
    let f = (*FN.get_or_init(|| {
        // SAFETY: `GetPointerType` has signature `BOOL GetPointerType(UINT32, POINTER_INPUT_TYPE *)`.
        load_user32_proc(c"GetPointerType").map(|p| unsafe { std::mem::transmute::<_, GetPointerTypeFn>(p) })
    }))?;
    let mut kind: POINTER_INPUT_TYPE = 0;
    // SAFETY: `kind` is a valid, aligned local out-parameter.
    (unsafe { f(pointer_id, &mut kind) } != 0).then_some(kind)
}

/// Resolves the [`PrimaryPointer`] and [`crate::el::PointerTelemetry`] for a `WindowEvent::Touch`
/// currently dispatching on Windows directly from `RuneWndProc`'s per-event `Win32PointerSample`.
#[doc(hidden)] pub fn current_touch_telemetry(
    touch_id: u64,
    _phase: crate::TouchPhase,
    fallback_pressure: Option<f32>,
    input_scale: f32,
) -> (PrimaryPointer, crate::el::PointerTelemetry) {
    match winit::platform::windows::current_pointer_sample_for(touch_id as u32) {
        Some(Win32PointerSample::Pen(info)) => {
            let telemetry = match info {
                Some(raw) => pen_info_to_telemetry(raw.into(), fallback_pressure),
                None => {
                    let metrics = fallback_pressure.map(|p| crate::PointerMetrics::new().with_pressure(p));
                    crate::el::PointerTelemetry::pen(touch_id, metrics).sanitized()
                }
            };
            (PrimaryPointer::Hover, telemetry)
        }
        Some(Win32PointerSample::Mouse | Win32PointerSample::Touchpad) => {
            (PrimaryPointer::Hover, crate::el::PointerTelemetry::mouse_with_id(touch_id))
        }
        Some(Win32PointerSample::Touch(info)) => {
            let telemetry = match info {
                Some(raw) => touch_info_to_telemetry(raw.into(), fallback_pressure, input_scale),
                None => {
                    let metrics = fallback_pressure.map(|p| crate::PointerMetrics::new().with_pressure(p));
                    crate::el::PointerTelemetry::touch(touch_id, metrics).sanitized()
                }
            };
            (PrimaryPointer::Touch, telemetry)
        }
        None => {
            let metrics = fallback_pressure.map(|p| crate::PointerMetrics::new().with_pressure(p));
            (PrimaryPointer::Touch, crate::el::PointerTelemetry::touch(touch_id, metrics).sanitized())
        }
    }
}

/// Resolves optional pen telemetry for a legacy Win32 mouse message promoted from a stylus
/// (`MI_WP_SIGNATURE` without touch bit 7), returning `None` for ordinary mice and touchpads.
#[inline]
#[doc(hidden)] pub fn current_promoted_telemetry() -> Option<crate::el::PointerTelemetry> {
    (current_promoted_source() == PromotedSource::Pen)
        .then(|| crate::el::PointerTelemetry::pen(0, None))
}

/// Ensures `RuneWndProc`'s unified system-settings hook is registered (pointer source telemetry
/// is captured natively inside `RuneWndProc` with zero per-window subclasses).
#[doc(hidden)] pub fn install(_window: &winit::window::Window) {
    super::dark_mode::ensure_theme_refresh_hook();
}

/// Ensures `RuneWndProc`'s unified system-settings hook is registered for an overlay `HWND`.
#[doc(hidden)] pub fn install_hwnd(_hwnd: HWND) {
    super::dark_mode::ensure_theme_refresh_hook();
}
