//! Windows native touch capability and pointer-source classification for `Cx::touch_controls`
//! and `Cx::hover_none`.
//!
//! Combines two Win32 signals:
//! 1. **System tablet posture** (`SM_MAXIMUMTOUCHES`, `SM_DIGITIZER`, `SM_CONVERTIBLESLATEMODE`,
//!    `SM_MOUSEPRESENT`): a ready touch digitizer in slate/tablet mode or without a mouse starts
//!    in touch-control mode, and `WM_SETTINGCHANGE` (`ConvertibleSlateMode` / `UserInteractionMode`)
//!    refreshes it without polling on ordinary redraws.
//! 2. **Live Win32 pointer messages** (`WM_TOUCH`, `WM_POINTERDOWN`, `WM_POINTERUPDATE`,
//!    `WM_POINTERUP`, `WM_POINTERCAPTURECHANGED`, and `GetMessageExtraInfo()` `MI_WP_SIGNATURE` bit 7): distinguishes finger
//!    touch (`WM_TOUCH`, `PT_TOUCH`) from pen/stylus (`PT_PEN`, pen-promoted mouse messages) and
//!    physical mouse/touchpad input, because winit delivers both `PT_TOUCH` and `PT_PEN` as
//!    `WindowEvent::Touch`.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetMessageExtraInfo, GetSystemMetrics, NID_EXTERNAL_TOUCH, NID_INTEGRATED_TOUCH, NID_READY,
    POINTER_INPUT_TYPE, PT_MOUSE, PT_PEN, PT_TOUCH, PT_TOUCHPAD, SM_CONVERTIBLESLATEMODE,
    SM_DIGITIZER, SM_MAXIMUMTOUCHES, SM_MOUSEPRESENT, WM_NCDESTROY, WM_POINTERCAPTURECHANGED,
    WM_POINTERDOWN, WM_POINTERUP, WM_POINTERUPDATE, WM_SETTINGCHANGE, WM_TOUCH,
};

use crate::runtime::PrimaryPointer;

const SUBCLASS: usize = 0x5255_4e54; // "RUNT"

/// Bumped whenever a window receives `WM_SETTINGCHANGE` for `ConvertibleSlateMode` or
/// `UserInteractionMode`, so redraws only re-query `GetSystemMetrics` after a real posture change.
static TABLET_SETTING_GEN: AtomicU64 = AtomicU64::new(0);

const MAX_TRACKED_POINTERS: usize = 32;

/// Live Win32 pointer message currently dispatching on this thread.
/// `pointer_id` is `Some(id)` for `WM_POINTER*` and `None` for `WM_TOUCH` or test overrides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CurrentPointerMessage {
    pointer_id: Option<u32>,
    kind: MessagePointerKind,
}

/// Per-`pointer_id` active and buffered-terminal source cache so re-entrant/buffered
/// `WM_POINTER*` events never inherit another live pointer's source.
struct PointerKindTable {
    active: Vec<(u32, MessagePointerKind)>,
    pending_terminal: Vec<(u32, MessagePointerKind)>,
}

impl PointerKindTable {
    const fn new() -> Self {
        Self { active: Vec::new(), pending_terminal: Vec::new() }
    }
}

thread_local! {
    /// Pointer source of the Win32 touch/pointer message currently dispatching on this thread.
    static CURRENT_POINTER: Cell<Option<CurrentPointerMessage>> = const { Cell::new(None) };
    /// Per-`pointer_id` active and pending-terminal pointer sources on this thread.
    static POINTER_KINDS: RefCell<PointerKindTable> = const { RefCell::new(PointerKindTable::new()) };
}

/// Snapshot of Win32 system metrics relevant to primary touch posture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SystemTouchMetrics {
    /// `GetSystemMetrics(SM_MAXIMUMTOUCHES)` (0 when no touch digitizer is installed).
    pub max_touches: i32,
    /// `GetSystemMetrics(SM_DIGITIZER) as u32`.
    pub digitizer: u32,
    /// `GetSystemMetrics(SM_CONVERTIBLESLATEMODE)` (0 = slate/tablet mode, non-zero = clamshell/desktop).
    pub slate_mode: i32,
    /// `GetSystemMetrics(SM_MOUSEPRESENT)` (0 = no mouse present, non-zero = mouse present).
    pub mouse_present: i32,
}

/// Whether a ready touch digitizer (integrated or external) is available.
pub(crate) const fn has_touch_digitizer(m: SystemTouchMetrics) -> bool {
    const TOUCH_MASK: u32 = NID_INTEGRATED_TOUCH | NID_EXTERNAL_TOUCH;
    m.max_touches > 0 && (m.digitizer & NID_READY) != 0 && (m.digitizer & TOUCH_MASK) != 0
}

/// Whether Windows is in a touch-first posture (ready touch digitizer AND either convertible
/// slate/tablet mode or no mouse installed).
pub(crate) const fn is_tablet_posture(m: SystemTouchMetrics) -> bool {
    has_touch_digitizer(m) && (m.slate_mode == 0 || m.mouse_present == 0)
}

/// Queries live Win32 touch/posture system metrics.
pub(crate) fn read_system_metrics() -> SystemTouchMetrics {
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

/// Whether the live Windows host is currently in a touch-first tablet posture.
pub(crate) fn system_tablet_mode() -> bool {
    is_tablet_posture(read_system_metrics())
}

/// Current `WM_SETTINGCHANGE` generation for tablet/slate-mode transitions.
#[inline]
pub(crate) fn setting_generation() -> u64 {
    TABLET_SETTING_GEN.load(Ordering::Acquire)
}

/// Source of a legacy Windows mouse message as encoded in `GetMessageExtraInfo()`.
///
/// Microsoft documents `MI_WP_SIGNATURE = 0xFF515700` (mask `0xFFFFFF00`) for pen/touch-promoted
/// mouse messages, with bit 7 (`0x80`) set for finger touch and clear for pen/stylus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PromotedSource {
    /// Genuine mouse or precision touchpad message (no `MI_WP_SIGNATURE`).
    Mouse,
    /// Synthesized from a pen/stylus (`0xFF51_5700..=0xFF51_577F`).
    Pen,
    /// Synthesized from finger touch (`0xFF51_5780..=0xFF51_57FF`).
    Touch,
}

/// Classifies a raw `GetMessageExtraInfo()` value into mouse, pen-promoted, or touch-promoted.
pub(crate) const fn classify_extra_info(info: usize) -> PromotedSource {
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
pub(crate) fn current_promoted_source() -> PromotedSource {
    // SAFETY: reads the calling thread's current message extra info; no pointers involved.
    classify_extra_info(unsafe { GetMessageExtraInfo() } as usize)
}

/// Pointer source of a Win32 touch/pointer message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MessagePointerKind {
    Touch,
    Pen,
    Hover,
}

impl MessagePointerKind {
    pub(crate) const fn primary_pointer(self) -> PrimaryPointer {
        match self {
            Self::Touch => PrimaryPointer::Touch,
            Self::Pen | Self::Hover => PrimaryPointer::Hover,
        }
    }
}

fn remember_pointer_kind(
    cache: &mut Vec<(u32, MessagePointerKind)>,
    pointer_id: u32,
    kind: MessagePointerKind,
) {
    if let Some((_, existing)) = cache.iter_mut().find(|(pid, _)| *pid == pointer_id) {
        *existing = kind;
        return;
    }
    if cache.len() >= MAX_TRACKED_POINTERS {
        cache.remove(0);
    }
    cache.push((pointer_id, kind));
}

fn find_pointer_kind(
    cache: &[(u32, MessagePointerKind)],
    pointer_id: u32,
) -> Option<MessagePointerKind> {
    cache.iter().find(|(pid, _)| *pid == pointer_id).map(|&(_, kind)| kind)
}

fn take_pointer_kind(
    cache: &mut Vec<(u32, MessagePointerKind)>,
    pointer_id: u32,
) -> Option<MessagePointerKind> {
    cache.iter().position(|(pid, _)| *pid == pointer_id).map(|idx| cache.swap_remove(idx).1)
}

fn pointer_input_type_to_kind(input_type: Option<POINTER_INPUT_TYPE>) -> Option<MessagePointerKind> {
    match input_type {
        Some(PT_TOUCH) => Some(MessagePointerKind::Touch),
        Some(PT_PEN) => Some(MessagePointerKind::Pen),
        Some(PT_MOUSE) | Some(PT_TOUCHPAD) => Some(MessagePointerKind::Hover),
        _ => None,
    }
}

/// Classifies a Win32 message into its pointer source, calling `query_pointer_type` with the
/// `WM_POINTER*` pointer ID (`LOWORD(wparam)`) when needed.
pub(crate) fn classify_win32_message(
    message: u32,
    wparam: usize,
    query_pointer_type: impl FnOnce(u32) -> Option<POINTER_INPUT_TYPE>,
) -> Option<MessagePointerKind> {
    match message {
        WM_TOUCH => Some(MessagePointerKind::Touch),
        WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP | WM_POINTERCAPTURECHANGED => {
            let pointer_id = (wparam & 0xFFFF) as u32;
            pointer_input_type_to_kind(query_pointer_type(pointer_id))
        }
        _ => None,
    }
}

fn classify_win32_message_with_table(
    message: u32,
    wparam: usize,
    query_pointer_type: impl FnOnce(u32) -> Option<POINTER_INPUT_TYPE>,
    table: &mut PointerKindTable,
) -> Option<MessagePointerKind> {
    let kind = classify_win32_message(message, wparam, query_pointer_type);
    let pointer_id = (wparam & 0xFFFF) as u32;
    match message {
        WM_POINTERDOWN | WM_POINTERUPDATE => {
            if let Some(k) = kind {
                take_pointer_kind(&mut table.pending_terminal, pointer_id);
                remember_pointer_kind(&mut table.active, pointer_id, k);
            }
            kind
        }
        WM_POINTERUP | WM_POINTERCAPTURECHANGED => {
            let cached = take_pointer_kind(&mut table.active, pointer_id);
            let resolved = kind.or(cached);
            if let Some(k) = resolved {
                remember_pointer_kind(&mut table.pending_terminal, pointer_id, k);
            }
            resolved
        }
        _ => kind,
    }
}

fn resolve_pointer_kind_for(
    pid: u32,
    phase: crate::TouchPhase,
    query_pointer_type: impl FnOnce(u32) -> Option<POINTER_INPUT_TYPE>,
) -> Option<MessagePointerKind> {
    let consume_terminal = matches!(phase, crate::TouchPhase::Ended | crate::TouchPhase::Cancelled);
    let current = CURRENT_POINTER.get();
    if let Some(CurrentPointerMessage { pointer_id: Some(live_id), kind }) = current {
        if live_id == pid {
            if consume_terminal {
                POINTER_KINDS.with(|table| {
                    take_pointer_kind(&mut table.borrow_mut().pending_terminal, pid);
                });
            }
            return Some(kind);
        }
    }
    let cached = POINTER_KINDS.with(|table| {
        let mut table = table.borrow_mut();
        let terminal = if consume_terminal {
            take_pointer_kind(&mut table.pending_terminal, pid)
        } else {
            find_pointer_kind(&table.pending_terminal, pid)
        };
        terminal.or_else(|| find_pointer_kind(&table.active, pid))
    });
    if let Some(kind) = cached {
        return Some(kind);
    }
    match current {
        Some(CurrentPointerMessage { pointer_id: None, kind }) => Some(kind),
        Some(CurrentPointerMessage { pointer_id: Some(_), .. }) => {
            pointer_input_type_to_kind(query_pointer_type(pid))
        }
        None => None,
    }
}

/// Whether a `WM_SETTINGCHANGE` area string (`lParam`) announces a tablet/slate posture change.
pub(crate) fn is_tablet_setting_change_area(area: Option<&str>) -> bool {
    matches!(
        area,
        Some(s) if s.eq_ignore_ascii_case("ConvertibleSlateMode")
            || s.eq_ignore_ascii_case("UserInteractionMode")
    )
}

fn wm_setting_change_area(lparam: LPARAM) -> Option<String> {
    if lparam == 0 {
        return None;
    }
    let ptr = std::ptr::with_exposed_provenance::<u16>(lparam as usize);
    // SAFETY: on `WM_SETTINGCHANGE`, a non-zero `lParam` points to a NUL-terminated UTF-16
    // setting-area string owned by the caller for the duration of the message. The scan reads one
    // `u16` at a time through the raw pointer and stops at the NUL or after 128 units, whichever
    // comes first, so it never reads past either.
    let len = unsafe { (0..128usize).take_while(|&i| *ptr.add(i) != 0).count() };
    // SAFETY: `ptr` is valid for `len` `u16` elements (all non-NUL, bounded above).
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    Some(String::from_utf16_lossy(slice))
}

/// Win32 `POINTER_PEN_INFO::penFlags` bitmask constants (`winuser.h`).
pub(crate) const PEN_FLAG_BARREL: u32 = 0x0001;
pub(crate) const PEN_FLAG_INVERTED: u32 = 0x0002;
pub(crate) const PEN_FLAG_ERASER: u32 = 0x0004;

/// Win32 `POINTER_PEN_INFO::penMask` validity bitmask constants (`winuser.h`).
pub(crate) const PEN_MASK_PRESSURE: u32 = 0x0001;
pub(crate) const PEN_MASK_ROTATION: u32 = 0x0002;
pub(crate) const PEN_MASK_TILT_X: u32 = 0x0004;
pub(crate) const PEN_MASK_TILT_Y: u32 = 0x0008;

/// Win32 `POINTER_TOUCH_INFO::touchMask` validity bitmask constants (`winuser.h`).
pub(crate) const TOUCH_MASK_CONTACTAREA: u32 = 0x0001;
pub(crate) const TOUCH_MASK_PRESSURE: u32 = 0x0004;

/// Maximum raw `pressure` value reported by Win32 `POINTER_PEN_INFO` and `POINTER_TOUCH_INFO`.
const WIN32_MAX_PRESSURE: f32 = 1024.0;

/// Pure-data projection of Win32 `POINTER_PEN_INFO` for unit-testable telemetry conversion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RawPenInfo {
    pub pointer_id: u32,
    pub pen_flags: u32,
    pub pen_mask: u32,
    pub pressure: u32,
    pub rotation: u32,
    pub tilt_x: i32,
    pub tilt_y: i32,
}

/// Pure-data projection of Win32 `POINTER_TOUCH_INFO` for unit-testable telemetry conversion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RawTouchInfo {
    pub pointer_id: u32,
    pub touch_mask: u32,
    pub contact_width_px: i32,
    pub contact_height_px: i32,
    pub pressure: u32,
}

/// Converts a Win32 [`RawPenInfo`] sample (plus optional winit fallback pressure) into
/// [`crate::el::PointerTelemetry`] with [`crate::PointerKind::Pen`].
pub(crate) fn pen_info_to_telemetry(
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

/// Converts a Win32 [`RawTouchInfo`] sample (plus optional winit fallback pressure) into
/// [`crate::el::PointerTelemetry`] with [`crate::PointerKind::Touch`], converting physical
/// `rcContact` pixels into logical view points via `input_scale`.
pub(crate) fn touch_info_to_telemetry(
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
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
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

pub(super) fn query_pointer_type(pointer_id: u32) -> Option<POINTER_INPUT_TYPE> {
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

fn query_pointer_pen_info(pointer_id: u32) -> Option<RawPenInfo> {
    use windows_sys::Win32::UI::Input::Pointer::POINTER_PEN_INFO;
    type GetPointerPenInfoFn = unsafe extern "system" fn(u32, *mut POINTER_PEN_INFO) -> i32;
    static FN: OnceLock<Option<GetPointerPenInfoFn>> = OnceLock::new();
    let f = (*FN.get_or_init(|| {
        // SAFETY: `GetPointerPenInfo` has signature `BOOL GetPointerPenInfo(UINT32, POINTER_PEN_INFO *)`.
        load_user32_proc(c"GetPointerPenInfo").map(|p| unsafe { std::mem::transmute::<_, GetPointerPenInfoFn>(p) })
    }))?;
    let mut info = POINTER_PEN_INFO::default();
    // SAFETY: `info` is a valid, aligned, zero-initialized out-parameter.
    if unsafe { f(pointer_id, &mut info) } == 0 {
        return None;
    }
    Some(RawPenInfo {
        pointer_id,
        pen_flags: info.penFlags,
        pen_mask: info.penMask,
        pressure: info.pressure,
        rotation: info.rotation,
        tilt_x: info.tiltX,
        tilt_y: info.tiltY,
    })
}

fn query_pointer_touch_info(pointer_id: u32) -> Option<RawTouchInfo> {
    use windows_sys::Win32::UI::Input::Pointer::POINTER_TOUCH_INFO;
    type GetPointerTouchInfoFn = unsafe extern "system" fn(u32, *mut POINTER_TOUCH_INFO) -> i32;
    static FN: OnceLock<Option<GetPointerTouchInfoFn>> = OnceLock::new();
    let f = (*FN.get_or_init(|| {
        // SAFETY: `GetPointerTouchInfo` has signature `BOOL GetPointerTouchInfo(UINT32, POINTER_TOUCH_INFO *)`.
        load_user32_proc(c"GetPointerTouchInfo").map(|p| unsafe { std::mem::transmute::<_, GetPointerTouchInfoFn>(p) })
    }))?;
    let mut info = POINTER_TOUCH_INFO::default();
    // SAFETY: `info` is a valid, aligned, zero-initialized out-parameter.
    if unsafe { f(pointer_id, &mut info) } == 0 {
        return None;
    }
    Some(RawTouchInfo {
        pointer_id,
        touch_mask: info.touchMask,
        contact_width_px: info.rcContact.right.saturating_sub(info.rcContact.left),
        contact_height_px: info.rcContact.bottom.saturating_sub(info.rcContact.top),
        pressure: info.pressure,
    })
}

#[cfg(test)]
thread_local! {
    static TEST_PEN_INFO: Cell<Option<RawPenInfo>> = const { Cell::new(None) };
    static TEST_TOUCH_INFO: Cell<Option<RawTouchInfo>> = const { Cell::new(None) };
}

/// Resolves the [`PrimaryPointer`] and [`crate::el::PointerTelemetry`] for a `WindowEvent::Touch`
/// currently being dispatched on Windows, querying `GetPointerPenInfo` / `GetPointerTouchInfo`
/// when inside a `WM_POINTER*` message and falling back to winit's `Touch::force`.
pub(crate) fn current_touch_telemetry(
    touch_id: u64,
    phase: crate::TouchPhase,
    fallback_pressure: Option<f32>,
    input_scale: f32,
) -> (PrimaryPointer, crate::el::PointerTelemetry) {
    let pid = touch_id as u32;
    let resolved_kind = resolve_pointer_kind_for(pid, phase, query_pointer_type);
    let primary = resolved_kind.map_or(PrimaryPointer::Touch, MessagePointerKind::primary_pointer);
    let telemetry = match resolved_kind {
        Some(MessagePointerKind::Pen) => {
            #[cfg(test)]
            let info = TEST_PEN_INFO.get().or_else(|| query_pointer_pen_info(pid));
            #[cfg(not(test))]
            let info = query_pointer_pen_info(pid);
            match info {
                Some(raw) => pen_info_to_telemetry(raw, fallback_pressure),
                None => {
                    let metrics = fallback_pressure.map(|p| crate::PointerMetrics::new().with_pressure(p));
                    crate::el::PointerTelemetry::pen(touch_id, metrics).sanitized()
                }
            }
        }
        Some(MessagePointerKind::Hover) => crate::el::PointerTelemetry::mouse_with_id(touch_id),
        Some(MessagePointerKind::Touch) | None => {
            #[cfg(test)]
            let info = TEST_TOUCH_INFO.get().or_else(|| {
                resolved_kind.and_then(|_| query_pointer_touch_info(pid))
            });
            #[cfg(not(test))]
            let info = resolved_kind.and_then(|_| query_pointer_touch_info(pid));
            match info {
                Some(raw) => touch_info_to_telemetry(raw, fallback_pressure, input_scale),
                None => {
                    let metrics = fallback_pressure.map(|p| crate::PointerMetrics::new().with_pressure(p));
                    crate::el::PointerTelemetry::touch(touch_id, metrics).sanitized()
                }
            }
        }
    };
    (primary, telemetry)
}

/// Resolves optional pen telemetry for a legacy Win32 mouse message promoted from a stylus
/// (`MI_WP_SIGNATURE` without touch bit 7), returning `None` for ordinary mice and touchpads.
#[inline]
pub(crate) fn current_promoted_telemetry() -> Option<crate::el::PointerTelemetry> {
    (current_promoted_source() == PromotedSource::Pen)
        .then(|| crate::el::PointerTelemetry::pen(0, None))
}

#[cfg(test)]
pub(crate) fn with_current_pen_info_for_test<R>(info: Option<RawPenInfo>, f: impl FnOnce() -> R) -> R {
    let prev = TEST_PEN_INFO.replace(info);
    let out = f();
    TEST_PEN_INFO.set(prev);
    out
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn with_current_touch_info_for_test<R>(info: Option<RawTouchInfo>, f: impl FnOnce() -> R) -> R {
    let prev = TEST_TOUCH_INFO.replace(info);
    let out = f();
    TEST_TOUCH_INFO.set(prev);
    out
}

#[cfg(test)]
pub(crate) fn with_current_pointer_for_test<R>(kind: Option<MessagePointerKind>, f: impl FnOnce() -> R) -> R {
    let prev = CURRENT_POINTER.replace(kind.map(|k| CurrentPointerMessage { pointer_id: None, kind: k }));
    let out = f();
    CURRENT_POINTER.set(prev);
    out
}

/// Scopes Win32 pointer-source tracking around a `WM_TOUCH` / `WM_POINTER*` dispatch.
pub(crate) fn with_win32_pointer_message<R>(
    message: u32,
    wparam: usize,
    query_pointer_type: impl FnOnce(u32) -> Option<POINTER_INPUT_TYPE>,
    dispatch: impl FnOnce() -> R,
) -> Option<R> {
    let kind = POINTER_KINDS.with(|table| {
        classify_win32_message_with_table(
            message,
            wparam,
            query_pointer_type,
            &mut table.borrow_mut(),
        )
    })?;
    let pointer_id = match message {
        WM_TOUCH => None,
        _ => Some((wparam & 0xFFFF) as u32),
    };
    let outer = CURRENT_POINTER.replace(Some(CurrentPointerMessage { pointer_id, kind }));
    let result = dispatch();
    CURRENT_POINTER.set(outer);
    Some(result)
}

/// Subclasses `window` to track the Win32 pointer source across `WM_TOUCH` / `WM_POINTER*`
/// and watch `WM_SETTINGCHANGE` for tablet/slate posture transitions.
pub(crate) fn install(window: &winit::window::Window) {
    let Some(hwnd) = super::hwnd(window) else { return };
    install_hwnd(hwnd);
}

/// Subclasses `hwnd` directly (for overlays that already hold an `HWND`).
pub(crate) fn install_hwnd(hwnd: HWND) {
    // SAFETY: the subclass holds no heap state and removes itself on `WM_NCDESTROY`.
    unsafe { SetWindowSubclass(hwnd, Some(subclass), SUBCLASS, 0); }
}

unsafe extern "system" fn subclass(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    if let Some(result) = with_win32_pointer_message(message, wparam, query_pointer_type, || {
        // SAFETY: forwards to the next procedure in this window's subclass chain.
        unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
    }) {
        return result;
    }
    if message == WM_SETTINGCHANGE {
        let area = wm_setting_change_area(lparam);
        if is_tablet_setting_change_area(area.as_deref()) {
            TABLET_SETTING_GEN.fetch_add(1, Ordering::Release);
            // Schedule an internal paint so winit delivers a redraw to reconcile the updated
            // tablet posture without marking the OS update region dirty.
            super::paint_wake::request_internal_paint(hwnd);
        } else if crate::platform::languages::is_locale_setting_change_area(area.as_deref()) {
            crate::platform::languages::notify_setting_change();
            crate::platform::hour_cycle::notify_setting_change();
            // Schedule an internal paint so winit delivers a redraw to reconcile the updated
            // preferred languages and time format without marking the OS update region dirty.
            super::paint_wake::request_internal_paint(hwnd);
        }
    } else if message == WM_NCDESTROY {
        // SAFETY: removes this subclass from the window being destroyed.
        unsafe { RemoveWindowSubclass(hwnd, Some(subclass), SUBCLASS); }
    }
    // SAFETY: forwards to the next procedure in this window's subclass chain.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

#[cfg(test)]
#[path = "touch_input_tests.rs"]
mod tests;
