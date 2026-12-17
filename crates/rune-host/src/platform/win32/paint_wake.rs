//! Separates app-only internal Win32 redraw wakes from real OS repaint debt (`WM_PAINT` expose).
//!
//! Win32 subclasses (custom caption buttons, DirectManipulation touchpad gestures, tablet/locale
//! `WM_SETTINGCHANGE`, and modal size-move `WM_TIMER` ticks) only hold an `HWND` and need to
//! schedule a `WM_PAINT` -> `WindowEvent::RedrawRequested` turn without marking the OS update
//! region dirty. Calling `InvalidateRect(hwnd, null, 0)` marks the full client area dirty, causing
//! `GetUpdateRect != 0` to report OS repaint debt and forcing `Win32CpuFrame` to copy the entire
//! DIB (`Blit::All`) even when pixels are unchanged.
//!
//! Instead, internal wakes use `RedrawWindow(hwnd, null, null_mut(), RDW_INTERNALPAINT)` — the
//! same modal-loop-compatible internal paint flag winit's `Window::request_redraw()` sets — and
//! never pass `RDW_VALIDATE` or erase an OS update region. Because `DefWindowProcW(WM_PAINT)`
//! clears `RDW_INTERNALPAINT` at the end of a paint dispatch, re-entrant internal wakes raised
//! while `WM_PAINT` is on the stack coalesce into a single post-paint `RDW_INTERNALPAINT`. Real
//! OS update regions observed on `WM_PAINT` entry are latched so even a `WM_PAINT` buffered by
//! winit retains `Blit::All` until a full CPU blit satisfies it.

#[cfg(target_os = "windows")]
use std::cell::RefCell;

#[cfg(target_os = "windows")]
use rune_win32::Win32::Foundation::HWND;
#[cfg(target_os = "windows")]
use rune_win32::Win32::Graphics::Gdi::{
    GetUpdateRect, RDW_INTERNALPAINT, RDW_NOINTERNALPAINT, RedrawWindow,
};
#[cfg(target_os = "windows")]
use rune_win32::Win32::UI::WindowsAndMessaging::IsWindow;

/// Reasons a Win32 CPU frame owes a full-client `Blit::All` instead of a tight dirty-rect blit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct FullBlitReasons {
    /// Win32 reported a non-empty OS update region (`GetUpdateRect != 0`) or a prior buffered
    /// `WM_PAINT` observed one before winit validated it.
    pub os_expose: bool,
    /// Client physical pixel dimensions changed since the last copied frame.
    pub resized: bool,
    /// Window DPI scale factor changed since the last copied frame.
    pub dpi_changed: bool,
    /// The DIB backing buffer was missing, newly created, or replaced since the last copied frame.
    pub backing_lost: bool,
}

impl FullBlitReasons {
    /// Whether any condition requires a full-client blit (`Blit::All`).
    #[inline]
    #[doc(hidden)] pub const fn needs_full_blit(self) -> bool {
        self.os_expose || self.resized || self.dpi_changed || self.backing_lost
    }
}

/// Presentation decision for an already-shown Win32 CPU window (`Shown::Copied`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum BlitDecision {
    /// Unchanged pixels and no OS/geometry/backing full-blit debt: issue 0 GDI `BitBlt` calls.
    Skip,
    /// Only damaged tiles changed and no full-blit debt is owed: copy dirty bounds only.
    DirtyRects,
    /// Real OS expose, resize, DPI change, or lost/replaced DIB backing: copy the full client.
    Full,
}

/// Decides whether a Win32 CPU frame skips blitting, copies only dirty tile bounds, or copies
/// the full client area (`Blit::All`).
#[inline]
#[doc(hidden)] pub const fn decide_cpu_blit(reasons: FullBlitReasons, has_dirty_rects: bool) -> BlitDecision {
    if reasons.needs_full_blit() {
        BlitDecision::Full
    } else if has_dirty_rects {
        BlitDecision::DirtyRects
    } else {
        BlitDecision::Skip
    }
}

/// Per-HWND state separating coalesced internal paint wakes from real OS expose debt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct PaintWakeState {
    /// Nesting depth of active `WM_PAINT` / scoped `run_in_paint` dispatches for this HWND.
    #[doc(hidden)] pub paint_depth: u32,
    /// Whether an internal wake (`RDW_INTERNALPAINT`) is already queued with Windows outside
    /// `WM_PAINT`, coalescing repeat internal wakes into one Win32 call.
    #[doc(hidden)] pub internal_wake_queued: bool,
    /// Whether an internal wake arrived while `paint_depth > 0` (or was pending before a scoped
    /// `run_in_paint` `BeginPaint` cleared `RDW_INTERNALPAINT`) and must re-arm after
    /// `DefWindowProcW`/`EndPaint` completes.
    #[doc(hidden)] pub rearm_after_paint: bool,
    /// Whether Windows reported a real non-empty OS update region on `WM_PAINT` entry that has
    /// not yet been satisfied by a full CPU blit (`Blit::All`).
    #[doc(hidden)] pub os_expose_owed: bool,
}

impl PaintWakeState {
    /// Whether a real OS repaint is owed given the live `GetUpdateRect != 0` query.
    #[inline]
    #[doc(hidden)] pub const fn repaint_owed(self, live_os_update_region: bool) -> bool {
        live_os_update_region || self.os_expose_owed
    }

    /// Whether this HWND is currently inside a `WM_PAINT` dispatch.
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)] pub const fn in_paint(self) -> bool {
        self.paint_depth > 0
    }

    /// Whether an internal wake is currently coalesced and queued for this HWND.
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)] pub const fn internal_wake_queued(self) -> bool {
        self.internal_wake_queued
    }

    /// Whether a post-paint `RDW_INTERNALPAINT` re-arm is pending for this HWND.
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)] pub const fn rearm_after_paint(self) -> bool {
        self.rearm_after_paint
    }

    /// Whether latched OS expose debt is currently owed for this HWND.
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)] pub const fn os_expose_owed(self) -> bool {
        self.os_expose_owed
    }
}

/// Input events for [`step_paint_wake`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PaintWakeEvent {
    /// An app-only scheduling source (caption hover/press, DirectManipulation, tablet/locale
    /// setting change, or modal size-move timer tick) needs a `WM_PAINT` turn without adding OS
    /// update-region debt.
    RequestInternalPaint,
    /// A normal `WM_PAINT` entered the subclass before forwarding to winit.
    /// `has_os_update_region` is the read-only `GetUpdateRect(hwnd, null_mut(), 0) != 0` query.
    BeginWmPaint { has_os_update_region: bool },
    /// The normal `WM_PAINT` returned from winit / `DefWindowProcW`.
    EndWmPaint,
    /// A synchronous `run_in_paint` (`BeginPaint`/`EndPaint`) entered the subclass.
    /// `has_os_update_region` is the read-only `GetUpdateRect(hwnd, null_mut(), 0) != 0` query
    /// sampled before `BeginPaint` validates the update region.
    BeginScopedPaint { has_os_update_region: bool },
    /// The synchronous `run_in_paint` finished `EndPaint`.
    EndScopedPaint,
    /// `win32::drop_paint` cleared `RDW_INTERNALPAINT` (`RDW_NOINTERNALPAINT`) without validating
    /// or erasing the OS update region.
    DropInternalPaint,
    /// A full CPU blit (`Blit::All`) satisfied any latched OS expose debt.
    AcknowledgeOsExpose,
}

/// Side effect emitted by [`step_paint_wake`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PaintWakeEffect {
    /// No Win32 call needed (coalesced, deferred until paint exit, or state-only update).
    None,
    /// Issue `RedrawWindow(hwnd, null, null_mut(), RDW_INTERNALPAINT)` — never invalidates or
    /// validates the OS update region.
    RequestInternalPaint,
}

/// Pure state transition for one tracked HWND's internal paint wake and OS expose debt.
#[doc(hidden)] pub fn step_paint_wake(
    state: &mut PaintWakeState,
    event: PaintWakeEvent,
) -> PaintWakeEffect {
    match event {
        PaintWakeEvent::RequestInternalPaint => {
            if state.paint_depth > 0 {
                state.rearm_after_paint = true;
                PaintWakeEffect::None
            } else if state.internal_wake_queued {
                PaintWakeEffect::None
            } else {
                state.internal_wake_queued = true;
                PaintWakeEffect::RequestInternalPaint
            }
        }
        PaintWakeEvent::BeginWmPaint { has_os_update_region } => {
            state.paint_depth = state.paint_depth.saturating_add(1);
            state.internal_wake_queued = false;
            if has_os_update_region {
                state.os_expose_owed = true;
            }
            PaintWakeEffect::None
        }
        PaintWakeEvent::BeginScopedPaint { has_os_update_region } => {
            state.paint_depth = state.paint_depth.saturating_add(1);
            if state.internal_wake_queued {
                state.internal_wake_queued = false;
                state.rearm_after_paint = true;
            }
            if has_os_update_region {
                state.os_expose_owed = true;
            }
            PaintWakeEffect::None
        }
        PaintWakeEvent::EndWmPaint | PaintWakeEvent::EndScopedPaint => {
            state.paint_depth = state.paint_depth.saturating_sub(1);
            if state.paint_depth == 0 && state.rearm_after_paint {
                state.rearm_after_paint = false;
                state.internal_wake_queued = true;
                PaintWakeEffect::RequestInternalPaint
            } else {
                PaintWakeEffect::None
            }
        }
        PaintWakeEvent::DropInternalPaint => {
            state.internal_wake_queued = false;
            PaintWakeEffect::None
        }
        PaintWakeEvent::AcknowledgeOsExpose => {
            state.os_expose_owed = false;
            PaintWakeEffect::None
        }
    }
}

#[cfg(target_os = "windows")]
struct WindowWakeEntry {
    hwnd: usize,
    #[doc(hidden)] pub state: PaintWakeState,
}

#[cfg(target_os = "windows")]
thread_local! {
    /// Per-HWND wake and OS-expose tracking for windows subclassed by `dpi_drag`.
    static STATES: RefCell<Vec<WindowWakeEntry>> = const { RefCell::new(Vec::new()) };
}

/// Registers `hwnd` for coalesced internal-wake and OS-expose tracking (cleaned up on
/// `WM_NCDESTROY` via [`unregister`]).
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn register(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    let key = hwnd.addr();
    STATES.with(|list| {
        let mut list = list.borrow_mut();
        if !list.iter().any(|e| e.hwnd == key) {
            list.push(WindowWakeEntry { hwnd: key, state: PaintWakeState::default() });
        }
    });
}

/// Removes `hwnd` from wake tracking on `WM_NCDESTROY`.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn unregister(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    let key = hwnd.addr();
    STATES.with(|list| {
        let mut list = list.borrow_mut();
        if let Some(pos) = list.iter().position(|e| e.hwnd == key) {
            list.swap_remove(pos);
        }
    });
}

#[cfg(target_os = "windows")]
fn step_tracked(hwnd: HWND, event: PaintWakeEvent) -> PaintWakeEffect {
    if hwnd.is_null() {
        return PaintWakeEffect::None;
    }
    let key = hwnd.addr();
    STATES.with(|list| {
        let mut list = list.borrow_mut();
        match list.iter_mut().find(|e| e.hwnd == key) {
            Some(entry) => step_paint_wake(&mut entry.state, event),
            None => PaintWakeEffect::None,
        }
    })
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn apply_effect(hwnd: HWND, effect: PaintWakeEffect) {
    if effect != PaintWakeEffect::RequestInternalPaint || hwnd.is_null() {
        return;
    }
    // SAFETY: `IsWindow` checks liveness on a thread-owned HWND; `RedrawWindow` with
    // `RDW_INTERNALPAINT` and null rect/region schedules `WM_PAINT` (including inside modal
    // size-move loops) without invalidating or validating the OS update region.
    unsafe {
        if IsWindow(hwnd) != 0 {
            RedrawWindow(hwnd, std::ptr::null(), std::ptr::null_mut(), RDW_INTERNALPAINT);
        }
    }
}

/// Schedules a modal-loop-compatible internal `WM_PAINT` wake for `hwnd` without invalidating
/// or validating the OS update region.
///
/// For tracked windows (registered by `dpi_drag::follow_suggested_rect`), repeat wakes outside
/// `WM_PAINT` coalesce into one `RedrawWindow(..., RDW_INTERNALPAINT)` call, and wakes raised
/// while `WM_PAINT` is on the stack defer until after `DefWindowProcW`/`EndPaint` completes.
/// Untracked windows (such as overlays) issue `RDW_INTERNALPAINT` directly, which Win32 coalesces
/// without touching the OS update region.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn request_internal_paint(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    let key = hwnd.addr();
    let effect = STATES.with(|list| {
        let mut list = list.borrow_mut();
        match list.iter_mut().find(|e| e.hwnd == key) {
            Some(entry) => step_paint_wake(&mut entry.state, PaintWakeEvent::RequestInternalPaint),
            None => PaintWakeEffect::RequestInternalPaint,
        }
    });
    apply_effect(hwnd, effect);
}

/// Drops a pending internal paint flag (`RDW_NOINTERNALPAINT`) without validating or erasing any
/// real OS update region.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
#[doc(hidden)] pub fn drop_internal_paint(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    step_tracked(hwnd, PaintWakeEvent::DropInternalPaint);
    // SAFETY: `IsWindow` checks liveness on a thread-owned HWND; `RDW_NOINTERNALPAINT` clears
    // only the internal paint flag and never passes `RDW_VALIDATE`.
    unsafe {
        if IsWindow(hwnd) != 0 {
            RedrawWindow(hwnd, std::ptr::null(), std::ptr::null_mut(), RDW_NOINTERNALPAINT);
        }
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn has_live_os_update_region(hwnd: HWND) -> bool {
    if hwnd.is_null() {
        return false;
    }
    // SAFETY: read-only Win32 queries on a thread-owned HWND; `GetUpdateRect` with a null rect
    // and `bErase = 0` never erases or validates the update region.
    unsafe { IsWindow(hwnd) != 0 && GetUpdateRect(hwnd, std::ptr::null_mut(), 0) != 0 }
}

/// Whether `hwnd` currently owes a real OS repaint (live `GetUpdateRect != 0` or an OS expose
/// latched on `WM_PAINT` entry that has not yet been satisfied by a full CPU blit).
///
/// Read-only: never validates or erases the OS update region.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn repaint_owed(hwnd: HWND) -> bool {
    if hwnd.is_null() {
        return false;
    }
    let live = has_live_os_update_region(hwnd);
    let key = hwnd.addr();
    STATES.with(|list| {
        let list = list.borrow();
        match list.iter().find(|e| e.hwnd == key) {
            Some(entry) => entry.state.repaint_owed(live),
            None => live,
        }
    })
}

/// Clears latched OS expose debt for `hwnd` after a full CPU blit (`Blit::All`) presented the
/// whole client area.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn acknowledge_os_expose(hwnd: HWND) {
    step_tracked(hwnd, PaintWakeEvent::AcknowledgeOsExpose);
}

/// RAII guard for a `WM_PAINT` dispatch on `hwnd`: re-arms any internal paint wake requested
/// while `WM_PAINT` was on the stack once `DefWindowProcW`/`EndPaint` returns.
#[cfg(target_os = "windows")]
#[must_use]
#[doc(hidden)] pub struct PaintGuard {
    hwnd: HWND,
    #[doc(hidden)] pub scoped: bool,
}

#[cfg(target_os = "windows")]
impl Drop for PaintGuard {
    fn drop(&mut self) {
        let event = if self.scoped {
            PaintWakeEvent::EndScopedPaint
        } else {
            PaintWakeEvent::EndWmPaint
        };
        let effect = step_tracked(self.hwnd, event);
        apply_effect(self.hwnd, effect);
    }
}

/// Enters a normal `WM_PAINT` dispatch in `dpi_drag::subclass`, recording whether Windows has a
/// real non-empty OS update region without validating or erasing it.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn enter_wm_paint(hwnd: HWND) -> PaintGuard {
    let has_os_update_region = has_live_os_update_region(hwnd);
    step_tracked(hwnd, PaintWakeEvent::BeginWmPaint { has_os_update_region });
    PaintGuard { hwnd, scoped: false }
}

/// Enters a synchronous `run_in_paint` (`BeginPaint`/`EndPaint`) dispatch in `dpi_drag::subclass`,
/// latching any pending OS update region (`GetUpdateRect`) before `BeginPaint` validates it and
/// preserving any already-queued internal wake so `BeginPaint` cannot drop it.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn enter_scoped_paint(hwnd: HWND) -> PaintGuard {
    let has_os_update_region = has_live_os_update_region(hwnd);
    step_tracked(hwnd, PaintWakeEvent::BeginScopedPaint { has_os_update_region });
    PaintGuard { hwnd, scoped: true }
}
