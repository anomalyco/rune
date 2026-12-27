//! Win32 `WM_TOUCH` and `WM_POINTER*` dispatch, sub-pixel mapping, and pointer-source cache.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem;
use std::ptr;

use rune_win32::core::BOOL;
use rune_win32::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use rune_win32::Win32::Graphics::Gdi::ScreenToClient;
use rune_win32::Win32::UI::Input::Pointer::{
    POINTER_FLAG_CANCELED, POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT, POINTER_FLAG_UP,
    POINTER_FLAG_UPDATE, POINTER_FLAGS, POINTER_INFO, POINTER_PEN_INFO, POINTER_TOUCH_INFO,
};
use rune_win32::Win32::UI::Input::Touch::{
    CloseTouchInputHandle, GetTouchInputInfo, TOUCHEVENTF_DOWN, TOUCHEVENTF_MOVE, TOUCHEVENTF_UP,
    TOUCHINPUT,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    POINTER_INPUT_TYPE, PT_MOUSE, PT_PEN, PT_TOUCH, PT_TOUCHPAD,
};

use crate::dpi::PhysicalPosition;
use crate::event::{Force, Touch, TouchPhase};
use crate::platform::windows::{Win32PenInfo, Win32PointerSample, Win32TouchInfo};
use crate::window::WindowId;

use super::{
    has_active_or_pending_os_drag, is_forwarded_drag_pointer, is_rune_pointer_active,
    set_forwarded_drag_pointer, set_rune_pointer_active,
};
use super::super::dll;
use super::super::wndproc::WindowData;
use super::super::{DEVICE_ID, hwnd_to_window_id, loword};

const INLINE_POINTER_BATCH: usize = 8;
/// Hard upper bound on `entries * pointers` records allocated for a single `WM_POINTER*` frame
/// history batch; larger histories are capped by keeping the newest rows that fit.
const MAX_POINTER_HISTORY: usize = 4096;

/// Plans `(requested_rows, total_records)` for `GetPointerFrameInfoHistory`, rejecting zero
/// dimensions or a single frame wider than `max_records` and capping the row count to keep the
/// newest rows within `max_records`.
#[inline]
fn plan_pointer_history_batch(
    entries: u32,
    pointers: u32,
    max_records: usize,
) -> Option<(u32, usize)> {
    let entries = usize::try_from(entries).ok()?;
    let pointers = usize::try_from(pointers).ok()?;
    if entries == 0 || pointers == 0 || pointers > max_records {
        return None;
    }
    let rows = entries.min(max_records / pointers);
    let total = rows.checked_mul(pointers)?;
    let rows_u32 = u32::try_from(rows).ok()?;
    Some((rows_u32, total))
}

/// Queries and fills a `GetPointerFrameInfoHistory`-style two-call buffer, capping oversized
/// histories to the newest rows that fit in [`MAX_POINTER_HISTORY`] and truncating the returned
/// slice to the rows actually written into the buffer.
fn read_pointer_frame_history<'a, T, F>(
    stack: &'a mut [T; INLINE_POINTER_BATCH],
    heap: &'a mut Vec<T>,
    mut fetch: F,
) -> Option<(&'a [T], usize)>
where
    T: Copy + Default,
    F: FnMut(&mut u32, &mut u32, Option<&mut [T]>) -> bool,
{
    let mut entries = 0u32;
    let mut pointers = 0u32;
    if !fetch(&mut entries, &mut pointers, None) {
        return None;
    }
    let (requested_rows, total) =
        plan_pointer_history_batch(entries, pointers, MAX_POINTER_HISTORY)?;
    let requested_pointers = pointers;
    entries = requested_rows;
    let infos = try_inline_or_heap(stack, heap, total)?;
    if !fetch(&mut entries, &mut pointers, Some(infos)) {
        return None;
    }
    if entries == 0 || pointers == 0 || pointers > requested_pointers {
        return None;
    }
    let written_rows = usize::try_from(entries.min(requested_rows)).ok()?;
    let pointers_per_frame = usize::try_from(pointers).ok()?;
    let written = written_rows
        .checked_mul(pointers_per_frame)
        .filter(|&n| (1..=infos.len()).contains(&n))?;
    Some((&infos[..written], pointers_per_frame))
}

#[inline]
pub(super) fn inline_or_heap<'a, T: Copy + Default, const N: usize>(
    stack: &'a mut [T; N],
    heap: &'a mut Vec<T>,
    len: usize,
) -> &'a mut [T] {
    if len <= N {
        &mut stack[..len]
    } else {
        heap.resize(len, T::default());
        heap.as_mut_slice()
    }
}

#[inline]
fn try_inline_or_heap<'a, T: Copy + Default, const N: usize>(
    stack: &'a mut [T; N],
    heap: &'a mut Vec<T>,
    len: usize,
) -> Option<&'a mut [T]> {
    if len <= N {
        return Some(&mut stack[..len]);
    }
    let bytes = len.checked_mul(mem::size_of::<T>())?;
    if bytes > isize::MAX as usize {
        return None;
    }
    if let Some(additional) = len.checked_sub(heap.len()) {
        heap.try_reserve(additional).ok()?;
    }
    heap.resize(len, T::default());
    Some(heap.as_mut_slice())
}

pub(super) unsafe fn handle_wm_touch(
    window: HWND,
    wparam: WPARAM,
    lparam: LPARAM,
    userdata: &WindowData,
) {
    let count = usize::from(loword(wparam as u32));
    let htouch = ptr::with_exposed_provenance_mut::<c_void>(lparam as usize);
    let mut stack_inputs = [TOUCHINPUT::default(); INLINE_POINTER_BATCH];
    let mut heap_inputs = Vec::new();
    let inputs = inline_or_heap(&mut stack_inputs, &mut heap_inputs, count);
    // SAFETY: reads `count` `TOUCHINPUT` structs from `htouch` and closes the handle afterwards.
    let ok = unsafe {
        GetTouchInputInfo(
            htouch,
            inputs.len() as u32,
            inputs.as_mut_ptr(),
            mem::size_of::<TOUCHINPUT>() as i32,
        ) != 0
    };
    if ok {
        let window_id = hwnd_to_window_id(window);
        for input in inputs.iter() {
            let mut pt = POINT { x: input.x / 100, y: input.y / 100 };
            // SAFETY: converts touch screen coordinate to `window` client coordinates.
            if unsafe { ScreenToClient(window, &mut pt) } == 0 {
                continue;
            }
            let phase = if (input.dwFlags & TOUCHEVENTF_DOWN) != 0 {
                TouchPhase::Started
            } else if (input.dwFlags & TOUCHEVENTF_UP) != 0 {
                TouchPhase::Ended
            } else if (input.dwFlags & TOUCHEVENTF_MOVE) != 0 {
                TouchPhase::Moved
            } else {
                continue;
            };
            let loc = PhysicalPosition::new(
                f64::from(pt.x) + f64::from(input.x % 100) / 100.0,
                f64::from(pt.y) + f64::from(input.y % 100) / 100.0,
            );
            userdata.event_loop_runner.send_touch_event(
                window_id,
                Touch {
                    device_id: DEVICE_ID,
                    phase,
                    location: loc,
                    force: None,
                    id: u64::from(input.dwID),
                },
                Some((None, Win32PointerSample::Touch(None))),
            );
        }
    }
    // SAFETY: closes the Win32 `HTOUCHINPUT` handle supplied by `WM_TOUCH`.
    crate::win32::ignore(unsafe { CloseTouchInputHandle(htouch) });
}

/// Splits a virtual-desktop coordinate into its floored integer pixel and non-negative sub-pixel
/// remainder in `[0.0, 1.0)` so negative coordinates on left/top monitors never shift by `-1.0 px`.
#[inline]
pub(crate) fn split_screen_subpixel(coord: f64) -> (i32, f64) {
    let base = coord.floor();
    (base as i32, coord - base)
}

/// Maps Win32 `POINTER_FLAGS` to a Rune [`TouchPhase`], returning `None` for hovering frames so
/// `DefWindowProcW` promotes them cleanly to `WM_SETCURSOR`/`WM_MOUSEMOVE`.
pub(crate) fn classify_pointer_phase(flags: POINTER_FLAGS) -> Option<TouchPhase> {
    if (flags & POINTER_FLAG_CANCELED) != 0 {
        Some(TouchPhase::Cancelled)
    } else if (flags & POINTER_FLAG_DOWN) != 0 {
        Some(TouchPhase::Started)
    } else if (flags & POINTER_FLAG_UP) != 0 {
        Some(TouchPhase::Ended)
    } else if (flags & POINTER_FLAG_UPDATE) != 0 && (flags & POINTER_FLAG_INCONTACT) != 0 {
        Some(TouchPhase::Moved)
    } else {
        None
    }
}

fn originating_handled_pointer_type(
    infos: &[POINTER_INFO],
    pointers: usize,
    originating_pointer_id: u32,
) -> Option<POINTER_INPUT_TYPE> {
    let current_frame_len = pointers.min(infos.len());
    infos[..current_frame_len]
        .iter()
        .find(|info| info.pointerId == originating_pointer_id)
        .filter(|info| classify_pointer_phase(info.pointerFlags).is_some())
        .map(|info| info.pointerType)
}

/// Returns whether the originating `pointer_id`'s current (most recent) record in a
/// `GetPointerFrameInfoHistory` buffer has a handled touch phase.
///
/// `GetPointerFrameInfoHistory` stores frames in reverse chronological order with `pointers`
/// records per frame, so `infos[..pointers]` is the current frame. Inspecting only the
/// originating pointer's current entry ensures an unrelated contact in the same frame or a
/// stale history sample never suppresses `DefWindowProcW` hover promotion.
pub(crate) fn pointer_frame_handles_originating(
    infos: &[POINTER_INFO],
    pointers: usize,
    originating_pointer_id: u32,
) -> bool {
    originating_handled_pointer_type(infos, pointers, originating_pointer_id).is_some()
}

unsafe fn pointer_info_client_location(
    window: HWND,
    info: &POINTER_INFO,
    get_rects: dll::GetPointerDeviceRectsFn,
) -> Option<PhysicalPosition<f64>> {
    let mut device_rect = RECT::default();
    let mut display_rect = RECT::default();
    // SAFETY: queries device and display bounds for `info.sourceDevice`.
    if unsafe { get_rects(info.sourceDevice, &mut device_rect, &mut display_rect) } == 0 {
        return None;
    }
    let dw = (device_rect.right - device_rect.left) as f64;
    let dh = (device_rect.bottom - device_rect.top) as f64;
    if dw == 0.0 || dh == 0.0 {
        return None;
    }
    let x = f64::from(display_rect.left)
        + f64::from(info.ptHimetricLocation.x)
            * (f64::from(display_rect.right - display_rect.left) / dw);
    let y = f64::from(display_rect.top)
        + f64::from(info.ptHimetricLocation.y)
            * (f64::from(display_rect.bottom - display_rect.top) / dh);
    let (px, fx) = split_screen_subpixel(x);
    let (py, fy) = split_screen_subpixel(y);
    let mut pt = POINT { x: px, y: py };
    // SAFETY: converts pointer desktop position to `window` client coordinates.
    if unsafe { ScreenToClient(window, &mut pt) } == 0 {
        return None;
    }
    Some(PhysicalPosition::new(f64::from(pt.x) + fx, f64::from(pt.y) + fy))
}

/// Per-frame touch or pen history records retrieved via `GetPointerFrameTouchInfoHistory` or
/// `GetPointerFramePenInfoHistory`, matching `GetPointerFrameInfoHistory`'s reverse-chronological
/// `[entries][pointers]` layout.
pub(super) enum PointerFrameHistory<'a> {
    None,
    Touch(&'a [POINTER_TOUCH_INFO]),
    Pen(&'a [POINTER_PEN_INFO]),
}

#[inline]
fn matches_pointer_sample(record: &POINTER_INFO, expected: &POINTER_INFO) -> bool {
    record.pointerType == expected.pointerType
        && record.pointerId == expected.pointerId
        && record.frameId == expected.frameId
        && record.PerformanceCount == expected.PerformanceCount
}

impl PointerFrameHistory<'_> {
    pub(super) fn touch_at(&self, index: usize, info: &POINTER_INFO) -> Option<POINTER_TOUCH_INFO> {
        let Self::Touch(records) = *self else {
            return None;
        };
        records.get(index).copied().filter(|rec| matches_pointer_sample(&rec.pointerInfo, info))
    }

    pub(super) fn pen_at(&self, index: usize, info: &POINTER_INFO) -> Option<POINTER_PEN_INFO> {
        let Self::Pen(records) = *self else {
            return None;
        };
        records.get(index).copied().filter(|rec| matches_pointer_sample(&rec.pointerInfo, info))
    }
}

/// Reads `entries * pointers` full touch or pen history records into `stack`/`heap`, returning
/// an empty slice when the Win32 export is missing, fails, or reports different dimensions.
pub(super) fn read_typed_pointer_frame_history<'a, T: Copy + Default, const N: usize>(
    get_history: Option<unsafe extern "system" fn(u32, *mut u32, *mut u32, *mut T) -> BOOL>,
    pointer_id: u32,
    entries: u32,
    pointers: u32,
    stack: &'a mut [T; N],
    heap: &'a mut Vec<T>,
) -> &'a [T] {
    let Some(get_history) = get_history else {
        return &[];
    };
    let Some(total) = (entries as usize).checked_mul(pointers as usize) else {
        return &[];
    };
    if total == 0 {
        return &[];
    }
    let Some(buf) = try_inline_or_heap(stack, heap, total) else {
        return &[];
    };
    let mut out_entries = entries;
    let mut out_pointers = pointers;
    // SAFETY: `buf` holds `entries * pointers` initialized `T` slots writable by `get_history`.
    let ok = unsafe {
        get_history(pointer_id, &mut out_entries, &mut out_pointers, buf.as_mut_ptr()) != 0
    };
    if ok && out_entries == entries && out_pointers == pointers {
        &buf[..total]
    } else {
        &[]
    }
}

pub(super) fn resolve_pointer_telemetry<FT, FP>(
    info: &POINTER_INFO,
    index: usize,
    history: &PointerFrameHistory<'_>,
    fallback_touch: FT,
    fallback_pen: FP,
) -> (Option<Force>, Option<Win32PointerSample>)
where
    FT: FnOnce(u32) -> Option<POINTER_TOUCH_INFO>,
    FP: FnOnce(u32) -> Option<POINTER_PEN_INFO>,
{
    match info.pointerType {
        PT_TOUCH => {
            let ti_opt = history.touch_at(index, info).or_else(|| fallback_touch(info.pointerId));
            let force = ti_opt.and_then(|ti| normalize_pressure(ti.pressure));
            let touch_info = ti_opt.map(|ti| Win32TouchInfo {
                pointer_id: info.pointerId,
                touch_mask: ti.touchMask,
                contact_width_px: ti.rcContact.right.saturating_sub(ti.rcContact.left),
                contact_height_px: ti.rcContact.bottom.saturating_sub(ti.rcContact.top),
                pressure: ti.pressure,
            });
            (force, Some(Win32PointerSample::Touch(touch_info)))
        }
        PT_PEN => {
            let pi_opt = history.pen_at(index, info).or_else(|| fallback_pen(info.pointerId));
            let force = pi_opt.and_then(|pi| normalize_pressure(pi.pressure));
            let pen_info = pi_opt.map(|pi| Win32PenInfo {
                pointer_id: info.pointerId,
                pen_flags: pi.penFlags,
                pen_mask: pi.penMask,
                pressure: pi.pressure,
                rotation: pi.rotation,
                tilt_x: pi.tiltX,
                tilt_y: pi.tiltY,
            });
            (force, Some(Win32PointerSample::Pen(pen_info)))
        }
        PT_MOUSE => (None, Some(Win32PointerSample::Mouse)),
        PT_TOUCHPAD => (None, Some(Win32PointerSample::Touchpad)),
        _ => (None, None),
    }
}

unsafe fn resolve_pointer_sample(
    window: HWND,
    info: &POINTER_INFO,
    index: usize,
    history: &PointerFrameHistory<'_>,
    get_rects: dll::GetPointerDeviceRectsFn,
) -> Option<(PhysicalPosition<f64>, Option<Force>, Option<Win32PointerSample>)> {
    // SAFETY: `window` and `info` belong to the live pointer frame being dispatched.
    let location = unsafe { pointer_info_client_location(window, info, get_rects) }?;
    let (force, sample) = resolve_pointer_telemetry(
        info,
        index,
        history,
        |pointer_id| {
            dll::get_pointer_touch_info().and_then(|f| {
                let mut ti = POINTER_TOUCH_INFO::default();
                // SAFETY: `ti` is a valid writable `POINTER_TOUCH_INFO`.
                (unsafe { f(pointer_id, &mut ti) } != 0).then_some(ti)
            })
        },
        |pointer_id| {
            dll::get_pointer_pen_info().and_then(|f| {
                let mut pi = POINTER_PEN_INFO::default();
                // SAFETY: `pi` is a valid writable `POINTER_PEN_INFO`.
                (unsafe { f(pointer_id, &mut pi) } != 0).then_some(pi)
            })
        },
    );
    Some((location, force, sample))
}

/// Temporarily records the active originating `WM_POINTERDOWN` contact while dispatching
/// `send_touch_event` without holding the `WindowState` mutex across the callback.
struct ActivePointerDownGuard<'a> {
    userdata: &'a WindowData,
    prev: Option<(u32, (i32, i32))>,
}

impl<'a> ActivePointerDownGuard<'a> {
    fn enter(userdata: &'a WindowData, pointer_id: u32, origin: (i32, i32)) -> Self {
        let prev = userdata.window_state_lock().active_pointer_down.replace((pointer_id, origin));
        Self { userdata, prev }
    }
}

impl Drop for ActivePointerDownGuard<'_> {
    fn drop(&mut self) {
        self.userdata.window_state_lock().active_pointer_down = self.prev;
    }
}

pub(super) struct PointerFrame<'a> {
    pub(super) infos: &'a [POINTER_INFO],
    pub(super) pointers_per_frame: usize,
    pub(super) pointer_id: u32,
    pub(super) is_pointer_down: bool,
}

type ResolvedPointerSample = (PhysicalPosition<f64>, Option<Force>, Option<Win32PointerSample>);

pub(super) fn dispatch_pointer_sample_batch<L, S>(
    window_id: WindowId,
    frame: PointerFrame<'_>,
    userdata: &WindowData,
    mut resolve: L,
    mut skip_frame: S,
) -> bool
where
    L: FnMut(usize, &POINTER_INFO) -> Option<ResolvedPointerSample>,
    S: FnMut(u32),
{
    if !pointer_frame_handles_originating(frame.infos, frame.pointers_per_frame, frame.pointer_id) {
        return false;
    }

    let current_frame_len = frame.pointers_per_frame.min(frame.infos.len());
    let mut originating_handled = false;
    let mut skipped_for_drag = false;
    for (idx, info) in frame.infos.iter().enumerate().rev() {
        let Some(phase) = classify_pointer_phase(info.pointerFlags) else {
            continue;
        };
        let is_originating = idx < current_frame_len && info.pointerId == frame.pointer_id;
        let skip_record = {
            let mut state = userdata.window_state_lock();
            if state.promoted_drag_pointer == Some(info.pointerId)
                || is_forwarded_drag_pointer(&state, info.pointerId)
            {
                set_rune_pointer_active(&mut state, info.pointerId, false);
                true
            } else if has_active_or_pending_os_drag(&state)
                && !is_rune_pointer_active(&state, info.pointerId)
            {
                if phase == TouchPhase::Started {
                    set_forwarded_drag_pointer(&mut state, info.pointerId, true);
                }
                true
            } else {
                false
            }
        };
        if skip_record {
            skipped_for_drag = true;
            continue;
        }
        let Some((location, force, sample)) = resolve(idx, info) else {
            continue;
        };
        let is_originating_down =
            frame.is_pointer_down && is_originating && phase == TouchPhase::Started;
        if is_originating {
            originating_handled = true;
        }
        {
            let mut state = userdata.window_state_lock();
            let in_contact = matches!(phase, TouchPhase::Started | TouchPhase::Moved);
            set_rune_pointer_active(&mut state, info.pointerId, in_contact);
        }
        if let Some(s) = sample {
            cache_pointer_source(info.pointerId, s, phase);
        }
        let origin = (location.x.floor() as i32, location.y.floor() as i32);
        userdata.event_loop_runner.send_touch_event_scoped(
            window_id,
            Touch {
                device_id: DEVICE_ID,
                phase,
                location,
                force,
                id: u64::from(info.pointerId),
            },
            sample.map(|s| (Some(info.pointerId), s)),
            || {
                is_originating_down
                    .then(|| ActivePointerDownGuard::enter(userdata, frame.pointer_id, origin))
            },
        );
    }

    let promoted = if frame.is_pointer_down {
        let mut state = userdata.window_state_lock();
        if state.promoted_drag_pointer == Some(frame.pointer_id) {
            set_rune_pointer_active(&mut state, frame.pointer_id, false);
            true
        } else {
            false
        }
    } else {
        false
    };
    if promoted {
        // The handler claimed an OS drag on this `WM_POINTERDOWN`. Drop the cached pointer source
        // and forward to `DefWindowProcW` without calling `SkipPointerFrameMessages` so Windows
        // promotes this contact to `VK_LBUTTON` + `MI_WP_SIGNATURE` mouse input. Do not synthesize
        // `TouchPhase::Cancelled`: `rune-host` already releases touch/pointer state on OS-drag
        // handoff (and preserves `TitlebarPress::Armed` on bare pen presses for double-tap zoom).
        let _ = take_cached_pointer_source(frame.pointer_id);
        return false;
    }

    if originating_handled && !skipped_for_drag {
        skip_frame(frame.pointer_id);
    }
    originating_handled
}

pub(super) unsafe fn handle_wm_pointer(
    window: HWND,
    is_pointer_down: bool,
    wparam: WPARAM,
    userdata: &WindowData,
) -> bool {
    let (Some(get_history), Some(skip_frame), Some(get_rects)) = (
        dll::get_pointer_frame_info_history(),
        dll::skip_pointer_frame_messages(),
        dll::get_pointer_device_rects(),
    ) else {
        return false;
    };
    let pointer_id = u32::from(loword(wparam as u32));
    let mut stack_infos = [POINTER_INFO::default(); INLINE_POINTER_BATCH];
    let mut heap_infos = Vec::new();
    let Some((infos, pointers_per_frame)) =
        read_pointer_frame_history(&mut stack_infos, &mut heap_infos, |entries, pointers, buf| {
            let out = buf.map_or(ptr::null_mut(), |slice| slice.as_mut_ptr());
            // SAFETY: when `out` is null this queries frame history dimensions; otherwise `out`
            // points to a writable `POINTER_INFO` slice sized for `*entries * *pointers`.
            unsafe { get_history(pointer_id, entries, pointers, out) != 0 }
        })
    else {
        return false;
    };
    let entries = (infos.len() / pointers_per_frame) as u32;
    let pointers = pointers_per_frame as u32;

    // Bail out before querying touch/pen history when the originating pointer is hovering so
    // high-frequency hover updates do not incur an extra Win32 syscall.
    let Some(originating_type) =
        originating_handled_pointer_type(infos, pointers_per_frame, pointer_id)
    else {
        return false;
    };

    let dispatch_with_history = |history: PointerFrameHistory<'_>| {
        dispatch_pointer_sample_batch(
            hwnd_to_window_id(window),
            PointerFrame { infos, pointers_per_frame, pointer_id, is_pointer_down },
            userdata,
            // SAFETY: `window` and `info` belong to the live pointer frame being dispatched.
            |idx, info| unsafe { resolve_pointer_sample(window, info, idx, &history, get_rects) },
            |id| {
                // SAFETY: marks pointer frame messages handled only after handling the originating
                // pointer's current frame entry.
                crate::win32::ignore(unsafe { skip_frame(id) });
            },
        )
    };

    // `GetPointerTouchInfo` and `GetPointerPenInfo` only return the newest sample for a pointer;
    // when Windows coalesces multiple readings into one frame message, fetch the full history so
    // each sample keeps its own pressure, contact area, tilt, rotation, and flags.
    if entries > 1 {
        match originating_type {
            PT_TOUCH => {
                let mut stack = [POINTER_TOUCH_INFO::default(); INLINE_POINTER_BATCH];
                let mut heap = Vec::new();
                let records = read_typed_pointer_frame_history(
                    dll::get_pointer_frame_touch_info_history(),
                    pointer_id,
                    entries,
                    pointers,
                    &mut stack,
                    &mut heap,
                );
                return dispatch_with_history(PointerFrameHistory::Touch(records));
            }
            PT_PEN => {
                let mut stack = [POINTER_PEN_INFO::default(); INLINE_POINTER_BATCH];
                let mut heap = Vec::new();
                let records = read_typed_pointer_frame_history(
                    dll::get_pointer_frame_pen_info_history(),
                    pointer_id,
                    entries,
                    pointers,
                    &mut stack,
                    &mut heap,
                );
                return dispatch_with_history(PointerFrameHistory::Pen(records));
            }
            _ => {}
        }
    }
    dispatch_with_history(PointerFrameHistory::None)
}

pub(super) const MAX_CACHED_POINTER_SOURCES: usize = 32;

thread_local! {
    static POINTER_SOURCES: RefCell<VecDeque<(u32, Win32PointerSample)>> = const { RefCell::new(VecDeque::new()) };
}

pub(super) fn cache_pointer_source(pointer_id: u32, sample: Win32PointerSample, phase: TouchPhase) {
    let kind_only = match sample {
        Win32PointerSample::Touch(_) => Win32PointerSample::Touch(None),
        Win32PointerSample::Pen(_) => Win32PointerSample::Pen(None),
        Win32PointerSample::Mouse => Win32PointerSample::Mouse,
        Win32PointerSample::Touchpad => Win32PointerSample::Touchpad,
    };
    POINTER_SOURCES.with(|list| {
        let mut list = list.borrow_mut();
        if matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) {
            list.retain(|(id, _)| *id != pointer_id);
            return;
        }
        if let Some((_, slot)) = list.iter_mut().find(|(id, _)| *id == pointer_id) {
            *slot = kind_only;
            return;
        }
        if list.len() >= MAX_CACHED_POINTER_SOURCES {
            let _ = list.pop_front();
        }
        list.push_back((pointer_id, kind_only));
    });
}

pub(super) fn take_cached_pointer_source(pointer_id: u32) -> Option<Win32PointerSample> {
    POINTER_SOURCES.with(|list| {
        let mut list = list.borrow_mut();
        list.iter()
            .position(|(id, _)| *id == pointer_id)
            .and_then(|i| list.swap_remove_back(i))
            .map(|(_, sample)| sample)
    })
}

pub(super) fn handle_wm_pointer_capture_changed(
    window: HWND,
    wparam: WPARAM,
    userdata: &WindowData,
) {
    let pointer_id = u32::from(loword(wparam as u32));
    set_rune_pointer_active(&mut userdata.window_state_lock(), pointer_id, false);
    let (live_pos, live_sample) = resolve_pointer_capture_info(window, pointer_id);
    let cached_sample = take_cached_pointer_source(pointer_id);
    let sample = live_sample.or(cached_sample);
    let location = live_pos
        .or_else(|| userdata.window_state_lock().mouse.last_position)
        .unwrap_or_else(|| PhysicalPosition::new(0.0, 0.0));
    userdata.event_loop_runner.send_touch_event(
        hwnd_to_window_id(window),
        Touch {
            device_id: DEVICE_ID,
            phase: TouchPhase::Cancelled,
            location,
            force: None,
            id: u64::from(pointer_id),
        },
        sample.map(|s| (Some(pointer_id), s)),
    );
}

fn resolve_pointer_capture_info(
    window: HWND,
    pointer_id: u32,
) -> (Option<PhysicalPosition<f64>>, Option<Win32PointerSample>) {
    let Some(get_info) = dll::get_pointer_info() else { return (None, None) };
    let mut info = POINTER_INFO::default();
    // SAFETY: `info` is a valid writable `POINTER_INFO` buffer for `GetPointerInfo`.
    if unsafe { get_info(pointer_id, &mut info) } == 0 {
        return (None, None);
    }
    let sample = match info.pointerType {
        PT_TOUCH => Some(Win32PointerSample::Touch(None)),
        PT_PEN => Some(Win32PointerSample::Pen(None)),
        PT_MOUSE => Some(Win32PointerSample::Mouse),
        PT_TOUCHPAD => Some(Win32PointerSample::Touchpad),
        _ => None,
    };
    if let Some(get_rects) = dll::get_pointer_device_rects() {
        // SAFETY: `window` and `info` belong to the live `WM_POINTERCAPTURECHANGED` dispatch.
        if let Some(pos) = unsafe { pointer_info_client_location(window, &info, get_rects) } {
            return (Some(pos), sample);
        }
    }
    let mut pt = info.ptPixelLocation;
    // SAFETY: converts pointer screen pixel coordinate to `window` client coordinates.
    let pos = (unsafe { ScreenToClient(window, &mut pt) } != 0)
        .then(|| PhysicalPosition::new(f64::from(pt.x), f64::from(pt.y)));
    (pos, sample)
}

fn normalize_pressure(pressure: u32) -> Option<Force> {
    (1..=1024).contains(&pressure).then(|| Force::Normalized(f64::from(pressure) / 1024.0))
}

#[cfg(test)]
#[path = "wm_pointer_tests.rs"]
mod tests;
