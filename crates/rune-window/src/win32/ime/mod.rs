//! IMM32 CJK composition reading, UTF-16 -> UTF-8 caret mapping, and candidate window anchoring.

pub(crate) mod candidate;
#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::ffi::{OsString, c_void};
use std::mem;
use std::os::windows::ffi::OsStringExt;
use std::ptr;
use std::sync::Mutex;

use rune_core::{FxBuildHasher, FxHashMap};
use rune_win32::Win32::Foundation::{HWND, LPARAM};
use rune_win32::Win32::System::SystemServices::LANG_KOREAN;
use rune_win32::Win32::UI::Input::Ime::{
    ATTR_TARGET_CONVERTED, ATTR_TARGET_NOTCONVERTED, CPS_CANCEL, CS_NOMOVECARET, GCS_COMPATTR,
    GCS_COMPCLAUSE, GCS_COMPSTR, GCS_CURSORPOS, GCS_RESULTSTR, HIMC, IACE_CHILDREN, IACE_DEFAULT,
    IME_COMPOSITION_STRING, ImmAssociateContextEx, ImmGetCompositionStringW, ImmGetContext,
    ImmNotifyIME, ImmReleaseContext, ImmSetCandidateWindow, ImmSetCompositionWindow,
    NI_COMPOSITIONSTR,
};
use rune_win32::Win32::UI::Input::KeyboardAndMouse::{GetFocus, GetKeyboardLayout};
use rune_win32::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_IMMENABLED};

use crate::dpi::{Position, Size};
use crate::event::{Ime, WindowEvent};
use crate::window::WindowId;

use self::candidate::{
    CandidateWindowState, build_candidate_form, build_composition_form, candidate_area_rect,
    candidate_indices,
};
use super::hooks;
use super::state::{ImeState, WindowState};
use super::wndproc::WindowData;
use super::{hwnd_to_window_id, loword, primarylangid};

thread_local! {
    static CANDIDATE_STATES: RefCell<FxHashMap<isize, CandidateWindowState>> =
        const { RefCell::new(FxHashMap::with_hasher(FxBuildHasher)) };
}

/// `WM_IME_COMPOSITION` `lParam` flags signaling a preedit text, caret, attribute, or clause update.
pub(crate) const WM_IME_COMPOSITION_PREEDIT_FLAGS: u32 =
    GCS_COMPSTR | GCS_CURSORPOS | GCS_COMPATTR | GCS_COMPCLAUSE;

/// RAII handle to a window's IMM32 input context (`HIMC`).
pub(crate) struct ImeContext {
    hwnd: HWND,
    himc: HIMC,
}

impl ImeContext {
    /// Acquires the current IMM32 context for `hwnd`.
    pub(crate) unsafe fn current(hwnd: HWND) -> Self {
        // SAFETY: caller ensures `hwnd` is a live window handle on this UI thread.
        let himc = unsafe { ImmGetContext(hwnd) };
        Self { hwnd, himc }
    }

    /// Reads the active preedit text and resolved UTF-8 `(start, end)` target-clause or caret range.
    pub(crate) unsafe fn get_composing_text_and_cursor(
        &self,
        lparam: LPARAM,
    ) -> Option<(String, Option<usize>, Option<usize>)> {
        // SAFETY: `self.himc` is owned by `self` and valid on this UI thread.
        let text = unsafe { self.get_composition_string(GCS_COMPSTR) }?;
        // SAFETY: same live `self.himc`.
        let attrs = unsafe { self.get_composition_data(GCS_COMPATTR) }.unwrap_or_default();
        let (first, last) = resolve_composition_cursor(&text, &attrs, || {
            // SAFETY: `GetKeyboardLayout(0)` queries the calling UI thread's active `HKL`.
            let hkl = unsafe { GetKeyboardLayout(0) };
            let is_korean = is_korean_hkl(hkl.addr());
            let cursor = if should_query_composition_cursor(&text, lparam, is_korean) {
                // SAFETY: same live `self.himc`.
                unsafe { self.get_composition_cursor(&text) }
            } else {
                None
            };
            normalize_composition_cursor(&text, is_korean, cursor)
        });
        Some((text, first, last))
    }

    /// Reads the committed result string (`GCS_RESULTSTR`).
    pub(crate) unsafe fn get_composed_text(&self) -> Option<String> {
        // SAFETY: `self.himc` is valid for the lifetime of `self`.
        unsafe { self.get_composition_string(GCS_RESULTSTR) }
    }

    unsafe fn get_composition_cursor(&self, text: &str) -> Option<usize> {
        // SAFETY: `self.himc` is a live context handle owned by `self`.
        let cursor = unsafe { ImmGetCompositionStringW(self.himc, GCS_CURSORPOS, ptr::null_mut(), 0) };
        cursor_utf16_to_utf8_byte(text, cursor)
    }

    unsafe fn get_composition_string(&self, mode: IME_COMPOSITION_STRING) -> Option<String> {
        // SAFETY: `self.himc` is live on this UI thread.
        let data = unsafe { self.get_composition_data(mode) }?;
        if data.len() % 2 != 0 {
            return None;
        }
        let shorts: Vec<u16> = data
            .chunks_exact(2)
            .map(|chunk| u16::from_ne_bytes([chunk[0], chunk[1]]))
            .collect();
        OsString::from_wide(&shorts).into_string().ok()
    }

    unsafe fn get_composition_data(&self, mode: IME_COMPOSITION_STRING) -> Option<Vec<u8>> {
        // SAFETY: querying byte size with `None` buffer and `0` length.
        let size = match unsafe { ImmGetCompositionStringW(self.himc, mode, ptr::null_mut(), 0) } {
            0 => return Some(Vec::new()),
            size if size < 0 => return None,
            size => size,
        };
        let mut buf = vec![0u8; size as usize];
        // SAFETY: `buf` is allocated with `size` writable bytes.
        let written = unsafe {
            ImmGetCompositionStringW(
                self.himc,
                mode,
                buf.as_mut_ptr().cast::<c_void>(),
                size as u32,
            )
        };
        if written < 0 {
            None
        } else {
            buf.truncate((written as usize).min(buf.len()));
            Some(buf)
        }
    }

    /// Updates both the composition window (`CFS_POINT`) and all active candidate windows
    /// (`CFS_EXCLUDE`) anchored at `(rc.left, rc.bottom)`.
    pub(crate) unsafe fn set_ime_cursor_area(&self, spot: Position, size: Size, scale_factor: f64) {
        // SAFETY: standard Win32 IMM availability check.
        if !unsafe { Self::system_has_ime() } {
            return;
        }
        let mask = if !self.hwnd.is_null() {
            CANDIDATE_STATES.with(|states| {
                states
                    .borrow_mut()
                    .entry(self.hwnd as isize)
                    .or_default()
                    .set_cursor_area(spot, size)
            })
        } else {
            1
        };
        if self.himc.is_null() {
            return;
        }
        let rc_area = candidate_area_rect(spot, size, scale_factor);
        let comp_form = build_composition_form(rc_area);
        // SAFETY: `self.himc` is valid and the form structs live for the duration of the calls.
        unsafe {
            crate::win32::ignore(ImmSetCompositionWindow(self.himc, &comp_form));
            for dw_index in candidate_indices(mask) {
                let cand_form = build_candidate_form(dw_index, rc_area);
                crate::win32::ignore(ImmSetCandidateWindow(self.himc, &cand_form));
            }
        }
    }

    /// Processes `WM_IME_NOTIFY` (`IMN_OPENCANDIDATE` / `IMN_CHANGECANDIDATE` / `IMN_CLOSECANDIDATE`)
    /// and immediately re-anchors all open candidate lists (`0..4`) when a list opens or updates.
    pub(crate) unsafe fn handle_ime_notify(
        hwnd: HWND,
        command: u32,
        lparam: isize,
        scale_factor: f64,
    ) {
        if hwnd.is_null() {
            return;
        }
        let refresh = CANDIDATE_STATES.with(|states| {
            let mut map = states.borrow_mut();
            map.entry(hwnd as isize).or_default().on_ime_notify(command, lparam)
        });
        let Some(((spot, size), mask)) = refresh else { return };
        // SAFETY: standard Win32 IMM availability check.
        if !unsafe { Self::system_has_ime() } {
            return;
        }
        // SAFETY: `hwnd` is a live window on this UI thread.
        let ctx = unsafe { Self::current(hwnd) };
        if ctx.himc.is_null() {
            return;
        }
        let rc_area = candidate_area_rect(spot, size, scale_factor);
        for dw_index in candidate_indices(mask) {
            let cand_form = build_candidate_form(dw_index, rc_area);
            // SAFETY: `ctx.himc` is non-null and `cand_form` is a valid stack struct.
            crate::win32::ignore(unsafe { ImmSetCandidateWindow(ctx.himc, &cand_form) });
        }
    }

    pub(crate) fn on_end_composition(hwnd: HWND) {
        if hwnd.is_null() {
            return;
        }
        CANDIDATE_STATES.with(|states| {
            if let Some(state) = states.borrow_mut().get_mut(&(hwnd as isize)) {
                state.on_end_composition();
            }
        });
    }

    pub(crate) fn remove_window_state(hwnd: HWND) {
        if hwnd.is_null() {
            return;
        }
        CANDIDATE_STATES.with(|states| {
            states.borrow_mut().remove(&(hwnd as isize));
        });
    }

    pub(crate) unsafe fn set_ime_allowed(hwnd: HWND, allowed: bool) {
        if !allowed && !hwnd.is_null() {
            CANDIDATE_STATES.with(|states| {
                if let Some(state) = states.borrow_mut().get_mut(&(hwnd as isize)) {
                    state.on_ime_allowed(false);
                }
            });
        }
        // SAFETY: standard Win32 IMM availability check.
        if !unsafe { Self::system_has_ime() } {
            return;
        }
        let flags = if allowed { IACE_DEFAULT } else { IACE_CHILDREN };
        // SAFETY: associates or disassociates the default IMM32 context on `hwnd`.
        crate::win32::ignore(unsafe { ImmAssociateContextEx(hwnd, ptr::null_mut(), flags) });
    }

    /// Applies an `ime_allowed` change on the UI thread, cancelling and detaching any active
    /// IMM32 composition when disabling and emitting teardown [`Ime`] events without holding
    /// `state`.
    ///
    /// # Safety
    /// Must be called on the UI thread owning `hwnd` (or with a null `hwnd`).
    pub(crate) unsafe fn apply_set_ime_allowed(
        hwnd: HWND,
        allowed: bool,
        state: &Mutex<WindowState>,
    ) {
        if allowed {
            state.lock().unwrap_or_else(|e| e.into_inner()).ime_allowed = true;
            // SAFETY: associates the default IMM32 context on `hwnd` on the UI thread.
            unsafe { Self::set_ime_allowed(hwnd, true) };
            return;
        }

        // SAFETY: standard Win32 IMM availability and focus checks on the UI thread.
        if !hwnd.is_null() && unsafe { Self::system_has_ime() && GetFocus() == hwnd } {
            // SAFETY: `hwnd` is a live focused window on this UI thread.
            let himc = unsafe { ImmGetContext(hwnd) };
            if !himc.is_null() {
                // SAFETY: cancels any in-flight composition string before detaching `himc`.
                crate::win32::ignore(unsafe {
                    ImmNotifyIME(himc, NI_COMPOSITIONSTR, CPS_CANCEL, 0)
                });
                // SAFETY: balances `ImmGetContext(hwnd)` above before detaching.
                crate::win32::ignore(unsafe { ImmReleaseContext(hwnd, himc) });
            }
        }
        // SAFETY: clears cached candidate state and detaches the default IMM32 context on `hwnd`.
        unsafe { Self::set_ime_allowed(hwnd, false) };

        let prev = {
            let mut ws = state.lock().unwrap_or_else(|e| e.into_inner());
            ws.ime_allowed = false;
            mem::replace(&mut ws.ime_state, ImeState::Disabled)
        };
        if prev == ImeState::Disabled || hwnd.is_null() {
            return;
        }
        let window_id = hwnd_to_window_id(hwnd);
        crate::win32::ignore(hooks::with_live_window(hwnd as isize, |wd| {
            if prev == ImeState::Preedit {
                wd.send_window_event(window_id, WindowEvent::Ime(Ime::Preedit(String::new(), None)));
            }
            wd.send_window_event(window_id, WindowEvent::Ime(Ime::Disabled));
        }));
    }

    unsafe fn system_has_ime() -> bool {
        // SAFETY: standard Win32 metric query.
        unsafe { GetSystemMetrics(SM_IMMENABLED) != 0 }
    }
}

impl Drop for ImeContext {
    fn drop(&mut self) {
        if !self.himc.is_null() {
            // SAFETY: releases the context obtained via `ImmGetContext`.
            crate::win32::ignore(unsafe { ImmReleaseContext(self.hwnd, self.himc) });
        }
    }
}

/// Handles `WM_IME_COMPOSITION` by reading commits (`GCS_RESULTSTR`) before preedit updates.
pub(crate) unsafe fn handle_ime_composition(
    window: HWND,
    window_id: WindowId,
    lparam: LPARAM,
    userdata: &WindowData,
) {
    let active = {
        let w = userdata.window_state_lock();
        w.ime_allowed && w.ime_state != ImeState::Disabled
    };
    if !active { return; }
    if lparam == 0 {
        userdata.send_window_event(window_id, WindowEvent::Ime(Ime::Preedit(String::new(), None)));
        return;
    }
    // SAFETY: `window` is a live HWND receiving `WM_IME_COMPOSITION` on the UI thread.
    let ctx = unsafe { ImeContext::current(window) };
    let mut committed = false;
    if (lparam as u32 & GCS_RESULTSTR) != 0 {
        // SAFETY: `ctx` holds a valid IMM32 context for `window`.
        if let Some(text) = unsafe { ctx.get_composed_text() } {
            committed = true;
            userdata.window_state_lock().ime_state = ImeState::Enabled;
            userdata.send_window_event(window_id, WindowEvent::Ime(Ime::Preedit(String::new(), None)));
            userdata.send_window_event(window_id, WindowEvent::Ime(Ime::Commit(text)));
        }
    }
    if has_preedit_update_flags(lparam) {
        // SAFETY: `ctx` holds a valid IMM32 context for `window`.
        if let Some((text, first, last)) = unsafe { ctx.get_composing_text_and_cursor(lparam) } {
            if should_emit_preedit(lparam, committed, text.is_empty()) {
                userdata.window_state_lock().ime_state = ImeState::Preedit;
                let range = first.map(|f| (f, last.unwrap_or(f)));
                userdata.send_window_event(window_id, WindowEvent::Ime(Ime::Preedit(text, range)));
            }
        }
    }
}

/// Returns whether `WM_IME_COMPOSITION`'s `lparam` signals a preedit text, caret, attribute, or
/// clause update (`GCS_COMPSTR | GCS_CURSORPOS | GCS_COMPATTR | GCS_COMPCLAUSE`).
pub(crate) const fn has_preedit_update_flags(lparam: isize) -> bool {
    (lparam as u32 & WM_IME_COMPOSITION_PREEDIT_FLAGS) != 0
}

/// Returns whether a queried composition string should emit `Ime::Preedit`.
pub(crate) const fn should_emit_preedit(lparam: isize, committed: bool, text_empty: bool) -> bool {
    !text_empty || (!committed && (lparam as u32 & GCS_COMPSTR) != 0)
}

/// Converts a Windows `GCS_CURSORPOS` UTF-16 code-unit offset into a valid UTF-8 byte index in
/// `text`, flooring mid-surrogate offsets to the start of the supplementary scalar and clamping
/// out-of-bounds offsets to `text.len()`.
pub(crate) fn utf16_offset_to_utf8_byte(text: &str, utf16_offset: usize) -> usize {
    let mut utf16_pos = 0usize;
    for (byte_idx, ch) in text.char_indices() {
        let len16 = ch.len_utf16();
        if utf16_pos + len16 > utf16_offset {
            return byte_idx;
        }
        utf16_pos += len16;
    }
    text.len()
}

/// Converts the raw `LONG` returned by `ImmGetCompositionStringW(himc, GCS_CURSORPOS, ...)` into
/// a UTF-8 byte offset in `text`.
pub(crate) fn cursor_utf16_to_utf8_byte(text: &str, cursor_utf16: i32) -> Option<usize> {
    (cursor_utf16 >= 0).then(|| utf16_offset_to_utf8_byte(text, cursor_utf16 as usize))
}

/// Returns whether a Win32 `HKL` uses `LANG_KOREAN` (`0x12`) as its primary language ID.
pub(crate) const fn is_korean_hkl(hkl: usize) -> bool {
    primarylangid(loword(hkl as u32)) as u32 == LANG_KOREAN
}

/// Returns whether `ImmGetCompositionStringW(himc, GCS_CURSORPOS, ...)` should be queried for a
/// non-targeted `WM_IME_COMPOSITION` update.
///
/// On a Korean `HKL`, when `CS_NOMOVECARET` is set without `GCS_CURSORPOS`, the IME updated the
/// composition string in place without refreshing the cursor slot, so skip reading a potentially
/// stale value. Non-Korean IMEs keep querying `GCS_CURSORPOS` even when `CS_NOMOVECARET` is set.
pub(crate) const fn should_query_composition_cursor(
    text: &str,
    lparam: isize,
    is_korean: bool,
) -> bool {
    let flags = lparam as u32;
    let has_no_move_caret = (flags & CS_NOMOVECARET) != 0;
    let has_cursor_pos = (flags & GCS_CURSORPOS) != 0;
    text.is_empty() || !(is_korean && has_no_move_caret && !has_cursor_pos)
}

/// Adjusts a fallback `GCS_CURSORPOS` UTF-8 byte offset for Korean IME composition updates.
///
/// The Windows Korean IME leaves the IMM32 cursor at `0` (and commonly sets `CS_NOMOVECARET` or
/// omits `GCS_CURSORPOS`) while composing an in-place Hangul syllable so legacy overwrite controls
/// sit before the syllable. For a bar caret on a Korean `HKL`, promote an absent or `0` offset to
/// `text.len()` so the caret renders after the composing syllable. Non-Korean IMEs (such as
/// Japanese and Chinese) keep their cursor unchanged, including explicit `Some(0)` and `None`,
/// even when `CS_NOMOVECARET` is set.
pub(crate) const fn normalize_composition_cursor(
    text: &str,
    is_korean: bool,
    cursor: Option<usize>,
) -> Option<usize> {
    if is_korean && !text.is_empty() && matches!(cursor, None | Some(0)) {
        Some(text.len())
    } else {
        cursor
    }
}

/// Resolves `(first, last)` UTF-8 byte offsets for a composition string from `GCS_COMPATTR`
/// attribute bytes (indexed by UTF-16 code unit), falling back to `get_cursor` (`GCS_CURSORPOS`).
pub(crate) fn resolve_composition_cursor(
    text: &str,
    attrs: &[u8],
    get_cursor: impl FnOnce() -> Option<usize>,
) -> (Option<usize>, Option<usize>) {
    let mut first = None;
    let mut last = None;
    let mut boundary_before_char = 0usize;
    let mut attr_idx = 0usize;

    for chr in text.chars() {
        let Some(attr) = attrs.get(attr_idx).copied() else { break };
        let char_is_targeted =
            u32::from(attr) == ATTR_TARGET_CONVERTED || u32::from(attr) == ATTR_TARGET_NOTCONVERTED;
        if first.is_none() && char_is_targeted {
            first = Some(boundary_before_char);
        } else if first.is_some() && last.is_none() && !char_is_targeted {
            last = Some(boundary_before_char);
        }
        boundary_before_char += chr.len_utf8();
        attr_idx += chr.len_utf16();
    }

    if first.is_some() && last.is_none() {
        last = Some(text.len());
    } else if first.is_none() {
        let cursor = get_cursor();
        first = cursor;
        last = cursor;
    }
    (first, last)
}