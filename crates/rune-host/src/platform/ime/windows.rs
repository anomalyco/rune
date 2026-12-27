//! Windows: what winit's IMM32 handling leaves out, from a subclass of the window's procedure.
//! - **Clauses:** a composition's clause boundaries (`GCS_COMPCLAUSE`) and which clause is being
//!   converted (`GCS_COMPATTR`), read as each `WM_IME_COMPOSITION` arrives, before winit turns
//!   it into a preedit with only the target range.
//! - **Reconversion and document feed:** `WM_IME_REQUEST`'s `IMR_RECONVERTSTRING` and
//!   `IMR_DOCUMENTFEED` answered with the focused field's paragraph (the runtime publishes it
//!   each frame), and `IMR_CONFIRMRECONVERTSTRING`'s range kept for the runtime to select, so the
//!   composition the input method starts replaces it.
//!
//! The input method sends these synchronously from inside the message loop; the runtime isn't
//! reachable there, so each answer comes from what it published, and each finding waits for it
//! in a cell, taken in order before the preedit it belongs to.

#![allow(unsafe_code)]
#![cfg_attr(not(feature = "text-edit"), allow(dead_code))]

use std::cell::RefCell;
use std::collections::hash_map::Entry;
use std::ops::Range;
use std::rc::Rc;

use rune_core::fx::FxHashMap;
use rune_win32::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use rune_win32::Win32::Graphics::Gdi::{ClientToScreen, InvalidateRect};
use rune_win32::Win32::System::SystemServices::LANG_KOREAN;
use rune_win32::Win32::UI::HiDpi::GetDpiForWindow;
use rune_win32::Win32::UI::Input::Ime::{
    ATTR_TARGET_CONVERTED, ATTR_TARGET_NOTCONVERTED, CPS_CANCEL, GCS_COMPATTR, GCS_COMPCLAUSE,
    GCS_COMPSTR, GCS_CURSORPOS, GCS_RESULTSTR, IACE_CHILDREN, IMECHARPOSITION, IMN_CHANGECANDIDATE,
    IMN_CLOSECANDIDATE, IMN_OPENCANDIDATE, IMN_SETCONVERSIONMODE, IMN_SETOPENSTATUS,
    IMR_CONFIRMRECONVERTSTRING, IMR_DOCUMENTFEED,
    IMR_QUERYCHARPOSITION, IMR_RECONVERTSTRING, ImmAssociateContextEx, ImmGetCompositionStringW,
    ImmGetContext, ImmIsIME, ImmNotifyIME, ImmReleaseContext, NI_COMPOSITIONSTR, RECONVERTSTRING,
};
use rune_win32::Win32::UI::Input::KeyboardAndMouse::{GetFocus, GetKeyboardLayout};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    GetClientRect, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION, WM_IME_NOTIFY, WM_IME_REQUEST,
    WM_IME_STARTCOMPOSITION, WM_INPUTLANGCHANGE,
};
use winit::platform::windows::{Win32HookOutcome, Win32ImeHook, WindowExtWindows};

use crate::edit::{Clause, ImeText};

const _: () = {
    assert!(GCS_COMPSTR == super::WINDOWS_GCS_COMPSTR);
    assert!(GCS_COMPATTR == super::WINDOWS_GCS_COMPATTR);
    assert!(GCS_COMPCLAUSE == super::WINDOWS_GCS_COMPCLAUSE);
    assert!(GCS_CURSORPOS == super::WINDOWS_GCS_CURSORPOS);
    assert!(LANG_KOREAN == super::WINDOWS_LANG_KOREAN as u32);
    assert!(IMN_CHANGECANDIDATE == super::WINDOWS_IMN_CHANGECANDIDATE);
    assert!(IMN_CLOSECANDIDATE == super::WINDOWS_IMN_CLOSECANDIDATE);
    assert!(IMN_OPENCANDIDATE == super::WINDOWS_IMN_OPENCANDIDATE);
    assert!(IMR_QUERYCHARPOSITION == super::WINDOWS_IMR_QUERYCHARPOSITION);
};

/// One window's published text, cursor area, and findings waiting for the runtime.
#[derive(Default)]
#[doc(hidden)] pub struct Window {
    #[doc(hidden)] pub text: Option<ImeText>,
    /// The focused field's logical IME caret/clause rect `[x, y, w, h]` and fallback scale.
    #[doc(hidden)] pub cursor_area: Option<([f32; 4], f64)>,
    /// The last composition string read, its clauses, and any decoded non-Korean cursor byte.
    clauses: Option<(String, Vec<Clause>, Option<usize>)>,
    /// The active non-empty composition string (`GCS_COMPSTR`), cleared when composition ends.
    composing: Option<String>,
    /// Target clause byte range inside `composing`, retained after `clauses` is consumed.
    target_clause: Option<Range<usize>>,
    /// A reconversion's range of the field's text, in bytes.
    select: Option<Range<usize>>,
    /// Whether `select` is waiting for a non-empty `GCS_RESULTSTR` commit queued in this batch.
    select_for_commit: bool,
    /// Set by `WM_INPUTLANGCHANGE` while no editable field is focused so the host immediately
    /// re-evaluates `ImeAllowed::Parked` on wake or before handling the next shortcut key.
    layout_changed: bool,
    /// Set when `WM_INPUTLANGCHANGE` detached `HIMC` natively (`IACE_CHILDREN`) for an IME/CJK
    /// layout while unfocused so `sync_ime` reconciles `ImeSync` + winit even if a text field
    /// focuses before the wake paint runs.
    os_detached: bool,
}

thread_local! {
    static WINDOWS: RefCell<FxHashMap<usize, Window>> = RefCell::new(FxHashMap::default());
}

fn with_windows<R>(f: impl FnOnce(&FxHashMap<usize, Window>) -> R) -> Option<R> {
    WINDOWS
        .try_with(|cell| cell.try_borrow().ok().map(|map| f(&map)))
        .ok()
        .flatten()
}

fn with_windows_mut<R>(f: impl FnOnce(&mut FxHashMap<usize, Window>) -> R) -> Option<R> {
    WINDOWS
        .try_with(|cell| cell.try_borrow_mut().ok().map(|mut map| f(&mut map)))
        .ok()
        .flatten()
}

fn key(window: &winit::window::Window) -> Option<(HWND, usize)> {
    let hwnd = crate::platform::win32::hwnd(window)?;
    Some((hwnd, hwnd.addr()))
}

/// Ensures the `RuneWndProc` IME hook is installed on `window` without altering published text or
/// cursor area, returning `true` iff the hook is active on this window.
#[doc(hidden)] pub fn install(window: &winit::window::Window) -> bool {
    let Some((_, k)) = key(window) else {
        return false;
    };
    WINDOWS.with_borrow_mut(|all| match all.entry(k) {
        Entry::Occupied(_) => true,
        Entry::Vacant(slot) => {
            if !window.set_win32_ime_hook(Some(Rc::new(ImeHook))) {
                return false;
            }
            slot.insert(Window::default());
            true
        }
    })
}

/// Consumes any pending `WM_INPUTLANGCHANGE` flag recorded while no editable field was focused.
#[doc(hidden)] pub fn take_layout_changed(window: &winit::window::Window) -> bool {
    let Some((_, k)) = key(window) else {
        return false;
    };
    WINDOWS.with_borrow_mut(|all| {
        all.get_mut(&k)
            .is_some_and(|w| std::mem::take(&mut w.layout_changed))
    })
}

/// Consumes any pending native `HIMC` detachment recorded by `WM_INPUTLANGCHANGE` while unfocused.
#[doc(hidden)] pub fn take_os_detached(window: &winit::window::Window) -> bool {
    let Some((_, k)) = key(window) else {
        return false;
    };
    WINDOWS.with_borrow_mut(|all| {
        all.get_mut(&k)
            .is_some_and(|w| std::mem::take(&mut w.os_detached))
    })
}

/// Publishes the focused field's text for the input method, installing the IME hook the first
/// time.
#[doc(hidden)] pub fn sync(window: &winit::window::Window, text: Option<ImeText>) {
    let Some((_, k)) = key(window) else { return };
    WINDOWS.with_borrow_mut(|all| match all.entry(k) {
        Entry::Occupied(mut entry) => {
            let w = entry.get_mut();
            if super::apply_windows_sync(&mut w.text, &mut w.composing, w.cursor_area.is_some(), text) {
                w.clear_composition(false);
            }
        }
        Entry::Vacant(slot) => {
            if !window.set_win32_ime_hook(Some(Rc::new(ImeHook))) {
                return;
            }
            slot.insert(Window::default()).text = text;
        }
    });
}

/// Publishes the focused field's logical cursor area and fallback scale factor for
/// `IMR_QUERYCHARPOSITION`, or clears it when IME is disabled.
#[doc(hidden)] pub fn sync_cursor_area(window: &winit::window::Window, area: Option<([f32; 4], f64)>) {
    let Some((_, k)) = key(window) else { return };
    WINDOWS.with_borrow_mut(|all| match all.entry(k) {
        Entry::Occupied(mut entry) => {
            let w = entry.get_mut();
            if w.cursor_area.is_some() != area.is_some() {
                crate::platform::input_source::mark_dirty_in_turn();
            }
            w.cursor_area = area;
            if area.is_none() {
                w.text = None;
                w.clear_composition(false);
            }
        }
        Entry::Vacant(slot) => {
            if area.is_none() {
                return;
            }
            if !window.set_win32_ime_hook(Some(Rc::new(ImeHook))) {
                return;
            }
            slot.insert(Window::default()).cursor_area = area;
            crate::platform::input_source::mark_dirty_in_turn();
        }
    });
}

/// The clauses and optional decoded `GCS_CURSORPOS` byte offset Windows gave composition
/// `preedit`, if it is non-empty and matches the composition last read. An empty `preedit`
/// leaves the stored slot intact so a clearing `Preedit("", None)` on
/// `GCS_RESULTSTR | GCS_COMPSTR` preserves the trailing composition's clauses.
#[doc(hidden)] pub fn take_composition(
    window: &winit::window::Window,
    preedit: &str,
) -> (Vec<Clause>, Option<usize>) {
    if preedit.is_empty() {
        return (Vec::new(), None);
    }
    let Some((_, k)) = key(window) else {
        return (Vec::new(), None);
    };
    WINDOWS.with_borrow_mut(|all| {
        all.get_mut(&k).map_or_else(
            || (Vec::new(), None),
            |w| super::take_windows_composition(&mut w.clauses, preedit),
        )
    })
}

/// The clauses Windows gave composition `preedit`, if it's the one last read.
#[doc(hidden)] pub fn take_clauses(window: &winit::window::Window, preedit: &str) -> Vec<Clause> {
    take_composition(window, preedit).0
}

/// A reconversion's range of the field's text, once.
#[doc(hidden)] pub fn take_select(window: &winit::window::Window) -> Option<Range<usize>> {
    let (_, k) = key(window)?;
    WINDOWS.with_borrow_mut(|all| {
        let w = all.get_mut(&k)?;
        w.select_for_commit = false;
        w.select.take()
    })
}

/// Whether any keyboard layout installed on this Windows session belongs to a right-to-left
/// language, matching Chrome's `IsRTLKeyboardLayoutInstalled` (`GetKeyboardLayoutList`).
#[doc(hidden)] pub fn has_rtl_keyboard_layout() -> bool {
    use rune_win32::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayoutList;
    // SAFETY: passing (0, null) queries the count of installed keyboard layouts.
    let count = unsafe { GetKeyboardLayoutList(0, std::ptr::null_mut()) };
    if count <= 0 {
        return false;
    }
    let mut layouts = vec![std::ptr::null_mut(); count as usize];
    // SAFETY: `layouts` has capacity for `count` HKL handles.
    let got = unsafe { GetKeyboardLayoutList(count, layouts.as_mut_ptr()) };
    if got <= 0 {
        return false;
    }
    layouts[..got.min(count) as usize]
        .iter()
        .any(|&hkl| super::is_rtl_primary_lang_id((hkl as usize as u16) & 0x03ff))
}

/// Whether a Win32 IME message arriving while no editable field is focused
/// (`cursor_area.is_none()`) must be suppressed in the `RUNI` subclass so keeping a non-secure
/// `HIMC` warm across internal focus hops never opens a stray composition or candidate popup.
///
/// `WM_IME_SETCONTEXT` is intentionally never suppressed or stripped here: Win32's default IME
/// window and TSF CUAS latch `ISC_SHOWUIALLCANDIDATEWINDOW` across the active context lifetime
/// (and do not resend `WM_IME_SETCONTEXT` on `Parked -> Enabled`), so stripping candidate-UI
/// bits suppresses the OS candidate window for the entire session. Vendored winit strips only
/// `ISC_SHOWUICOMPOSITIONWINDOW` while preserving `ISC_SHOWUIALLCANDIDATEWINDOW`.
#[doc(hidden)] pub const fn should_suppress_ime_message(message: u32, wparam: u32, text_focused: bool) -> bool {
    if text_focused {
        return false;
    }
    match message {
        WM_IME_STARTCOMPOSITION | WM_IME_COMPOSITION => true,
        WM_IME_NOTIFY => matches!(wparam, IMN_OPENCANDIDATE | IMN_CHANGECANDIDATE),
        _ => false,
    }
}

fn text_focused(hwnd: HWND) -> bool {
    with_windows(|all| {
        all.get(&hwnd.addr())
            .is_some_and(|w| w.cursor_area.is_some())
    })
    .unwrap_or(false)
}

impl Window {
    fn clear_composition(&mut self, keep_commit_select: bool) {
        self.target_clause = None;
        super::clear_windows_composition(
            &mut self.composing,
            &mut self.clauses,
            &mut self.select,
            &mut self.select_for_commit,
            keep_commit_select,
        );
    }
}

/// Clears any tracked composition state for `hwnd` without touching sibling windows.
pub(super) fn clear_composing(hwnd: HWND) {
    clear_composition(hwnd, false);
}

fn clear_composition(hwnd: HWND, keep_commit_select: bool) {
    let _ = with_windows_mut(|all| {
        if let Some(w) = all.get_mut(&hwnd.addr()) {
            w.clear_composition(keep_commit_select);
        }
    });
}

/// Cancels any active composition string on `hwnd`'s input context without touching winit's
/// `ime_allowed` flag. Guarded by `GetFocus() == hwnd` so a stray message on an unfocused
/// window never cancels a focused sibling window's shared default `HIMC` composition.
unsafe fn cancel_himc(hwnd: HWND) {
    clear_composing(hwnd);
    // SAFETY: `GetFocus` takes no pointers and returns this thread's focused `HWND` (or null).
    let focused = unsafe { GetFocus() };
    if !super::windows_should_cancel_ime(focused as isize, hwnd as isize) {
        return;
    }
    // SAFETY: `hwnd` is this thread's live, focused window; any non-null context is released here.
    unsafe {
        let himc = ImmGetContext(hwnd);
        if himc.is_null() {
            return;
        }
        ImmNotifyIME(himc, NI_COMPOSITIONSTR, CPS_CANCEL, 0);
        ImmReleaseContext(hwnd, himc);
    }
}

struct ImeHook;

impl Win32ImeHook for ImeHook {
    fn on_ime_message(
        &self,
        raw_hwnd: isize,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Win32HookOutcome {
        let hwnd = raw_hwnd as HWND;
        match message {
            WM_INPUTLANGCHANGE => {
                crate::platform::input_source::notify_windows_change();
                let hkl = std::ptr::without_provenance_mut(lparam as usize);
                // SAFETY: `hkl` is the Win32 `HKL` delivered in `WM_INPUTLANGCHANGE`'s `lParam`.
                let is_ime = unsafe { ImmIsIME(hkl) } != 0
                    || crate::input::host_events::windows_hkl_is_cjk(lparam as usize);
                let wake = with_windows_mut(|all| {
                    let Some(w) = all.get_mut(&hwnd.addr()) else {
                        return false;
                    };
                    if w.cursor_area.is_some() {
                        return false;
                    }
                    w.layout_changed = true;
                    if is_ime {
                        w.os_detached = true;
                    }
                    true
                })
                .unwrap_or(false);
                if wake {
                    if is_ime {
                        // SAFETY: `hwnd` is this live window; null `HIMC` + `IACE_CHILDREN` detaches.
                        unsafe {
                            ImmAssociateContextEx(hwnd, std::ptr::null_mut(), IACE_CHILDREN);
                        }
                    }
                    // SAFETY: `hwnd` is this live window; a null rect invalidates without erasing.
                    unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
                }
            }
            WM_IME_STARTCOMPOSITION => {
                if should_suppress_ime_message(message, wparam as u32, text_focused(hwnd)) {
                    // SAFETY: this window's own input context, guarded by `GetFocus() == hwnd`.
                    unsafe { cancel_himc(hwnd) };
                    return Win32HookOutcome::Handled(0);
                }
            }
            WM_IME_COMPOSITION
                if should_suppress_ime_message(message, wparam as u32, text_focused(hwnd)) =>
            {
                return Win32HookOutcome::Handled(0);
            }
            WM_IME_COMPOSITION if lparam == 0 => {
                clear_composition(hwnd, false);
            }
            WM_IME_COMPOSITION
                if (lparam as u32 & GCS_RESULTSTR) != 0
                    || super::windows_composition_has_preedit_update(lparam) =>
            {
                let flags = lparam as u32;
                let has_result = (flags & GCS_RESULTSTR) != 0;
                let has_preedit = super::windows_composition_has_preedit_update(lparam);
                let update_compstr = has_result || (flags & GCS_COMPSTR) != 0;
                // SAFETY: this window's own input context, released at once.
                let (result, clauses) =
                    unsafe { read_composition(hwnd, lparam, has_result, has_preedit) };
                let _ = with_windows_mut(|all| {
                    let Some(w) = all.get_mut(&hwnd.addr()) else {
                        return;
                    };
                    if let Some(committed) = result.as_deref().filter(|s| !s.is_empty()) {
                        super::apply_windows_commit(&mut w.text, committed);
                        if w.select.is_some() {
                            w.select_for_commit = true;
                        }
                    }
                    if has_preedit {
                        let empty_compstr = update_compstr
                            && clauses.as_ref().is_none_or(|(text, _, _)| text.is_empty());
                        if empty_compstr {
                            w.clear_composition(true);
                        } else {
                            if update_compstr {
                                w.composing = clauses.as_ref().map(|(text, _, _)| text.clone());
                            }
                            w.target_clause = clauses
                                .as_ref()
                                .filter(|(text, _, _)| w.composing.as_deref() == Some(text.as_str()))
                                .and_then(|(_, list, _)| {
                                    list.iter().find(|c| c.is_target()).map(Clause::range)
                                });
                            w.clauses = clauses;
                        }
                    } else if has_result {
                        w.clear_composition(true);
                    }
                });
            }
            WM_IME_ENDCOMPOSITION => {
                clear_composition(hwnd, true);
            }
            WM_IME_NOTIFY
                if matches!(wparam as u32, IMN_SETCONVERSIONMODE | IMN_SETOPENSTATUS) =>
            {
                crate::platform::input_source::notify_windows_change();
            }
            WM_IME_NOTIFY
                if matches!(wparam as u32, IMN_OPENCANDIDATE | IMN_CHANGECANDIDATE)
                    && should_suppress_ime_message(message, wparam as u32, text_focused(hwnd)) =>
            {
                return Win32HookOutcome::Handled(0);
            }
            WM_IME_REQUEST if matches!(wparam as u32, IMR_RECONVERTSTRING | IMR_DOCUMENTFEED) => {
                let feed = wparam as u32 == IMR_DOCUMENTFEED;
                let answer = with_windows(|all| {
                    let w = all.get(&hwnd.addr())?;
                    let (composing, target) = if feed {
                        (w.composing.clone(), w.target_clause.clone())
                    } else {
                        (None, None)
                    };
                    Some((w.text.clone()?, composing, target))
                })
                .flatten();
                if let Some((text, composing, target)) = answer {
                    let rs = std::ptr::with_exposed_provenance_mut::<RECONVERTSTRING>(lparam as usize);
                    // SAFETY: `lparam` is null (asking size) or the IME's buffer of that size.
                    return Win32HookOutcome::Handled(unsafe {
                        reconvert_string(&text, feed, composing.as_deref(), target, rs)
                    });
                }
            }
            WM_IME_REQUEST if wparam as u32 == IMR_CONFIRMRECONVERTSTRING => {
                if lparam == 0 {
                    return Win32HookOutcome::Handled(0);
                }
                let confirmed = with_windows_mut(|all| {
                    let Some(w) = all.get_mut(&hwnd.addr()) else {
                        return false;
                    };
                    if w.text.is_none() {
                        return false;
                    }
                    let rs = std::ptr::with_exposed_provenance::<RECONVERTSTRING>(lparam as usize);
                    // SAFETY: `lparam` is non-zero; fields copied by raw place reads.
                    let (offset, len) = unsafe {
                        (
                            (&raw const (*rs).dwCompStrOffset).read(),
                            (&raw const (*rs).dwCompStrLen).read(),
                        )
                    };
                    let ok = super::apply_windows_confirm_reconvert(
                        &mut w.text,
                        &mut w.select,
                        offset,
                        len,
                    );
                    if ok {
                        w.select_for_commit = false;
                    }
                    ok
                })
                .unwrap_or(false);
                return Win32HookOutcome::Handled(if confirmed { 1 } else { 0 });
            }
            WM_IME_REQUEST if wparam as u32 == IMR_QUERYCHARPOSITION && lparam != 0 => {
                let area =
                    with_windows(|all| all.get(&hwnd.addr()).and_then(|w| w.cursor_area)).flatten();
                if let Some((rect, fallback_scale)) = area {
                    let pos = std::ptr::with_exposed_provenance_mut::<IMECHARPOSITION>(lparam as usize);
                    // SAFETY: `query_char_position` validates alignment and `dwSize` via raw reads/writes.
                    return Win32HookOutcome::Handled(unsafe {
                        query_char_position(hwnd, rect, fallback_scale, pos)
                    });
                }
            }
            _ => {}
        }
        Win32HookOutcome::Pass
    }

    fn on_ncdestroy(&self, raw_hwnd: isize) {
        let hwnd = raw_hwnd as HWND;
        let _ = with_windows_mut(|all| {
            all.remove(&hwnd.addr());
        });
    }
}

/// Reads `GCS_RESULTSTR` (when `has_result`) and `GCS_COMPSTR` / `GCS_COMPCLAUSE` /
/// `GCS_COMPATTR` plus non-Korean `GCS_CURSORPOS` (when `has_preedit`) in a single `HIMC` borrow.
unsafe fn read_composition(
    hwnd: HWND,
    lparam: LPARAM,
    has_result: bool,
    has_preedit: bool,
) -> (Option<String>, Option<(String, Vec<Clause>, Option<usize>)>) {
    // SAFETY: the caller's window; the context is released before returning.
    unsafe {
        let himc = ImmGetContext(hwnd);
        if himc.is_null() {
            return (None, None);
        }
        let read = |what: u32| -> Vec<u8> {
            let n = ImmGetCompositionStringW(himc, what, std::ptr::null_mut(), 0);
            if n <= 0 {
                return Vec::new();
            }
            let mut buf = vec![0u8; n as usize];
            let got = ImmGetCompositionStringW(himc, what, buf.as_mut_ptr().cast(), n as u32);
            buf.truncate(got.max(0) as usize);
            buf
        };
        let result_bytes = has_result.then(|| read(GCS_RESULTSTR));
        let preedit_raw = if has_preedit {
            let (comp, clause, attr) = (read(GCS_COMPSTR), read(GCS_COMPCLAUSE), read(GCS_COMPATTR));
            let primary_lang = (GetKeyboardLayout(0).addr() & 0x03ff) as u16;
            let cursor_raw = if super::windows_should_query_cursor(primary_lang, lparam) {
                ImmGetCompositionStringW(himc, GCS_CURSORPOS, std::ptr::null_mut(), 0)
            } else {
                -1
            };
            Some((comp, clause, attr, primary_lang, cursor_raw))
        } else {
            None
        };
        ImmReleaseContext(hwnd, himc);
        let result = result_bytes.and_then(|bytes| super::decode_windows_utf16le(&bytes));
        let clauses = preedit_raw.and_then(|(comp, clause, attr, primary_lang, cursor_raw)| {
            let (text, clauses) = super::parse_windows_clauses(&comp, &clause, &attr, |a| {
                matches!(a as u32, ATTR_TARGET_CONVERTED | ATTR_TARGET_NOTCONVERTED)
            })?;
            let cursor_byte = super::windows_cursor_byte(&text, primary_lang, cursor_raw);
            Some((text, clauses, cursor_byte))
        });
        (result, clauses)
    }
}

/// Answers `IMR_RECONVERTSTRING` (the exact active selection, to convert again) or
/// `IMR_DOCUMENTFEED` (the paragraph around the caret with any active composing preedit spliced
/// over the selection and optional target clause offsets): the byte size when `rs` is null, else
/// the struct and UTF-16 string written there.
unsafe fn reconvert_string(
    text: &ImeText,
    feed: bool,
    composing: Option<&str>,
    target_clause: Option<Range<usize>>,
    rs: *mut RECONVERTSTRING,
) -> LRESULT {
    let (units, (comp_start_u16, comp_len_u16), (target_start_u16, target_len_u16)) = if feed {
        super::document_feed_spliced(text, composing, target_clause)
    } else {
        let range = super::reconvert_utf16_range(text, false);
        (text.text.encode_utf16().collect(), range, range)
    };
    let head = std::mem::size_of::<RECONVERTSTRING>();
    let size = head + (units.len() + 1) * 2;
    if rs.is_null() {
        return size as LRESULT;
    }
    let comp_offset_bytes = comp_start_u16.saturating_mul(2);
    let target_offset_bytes = target_start_u16.saturating_mul(2);
    // SAFETY: the input method's buffer holds `size` bytes: the struct, then the string.
    unsafe {
        if ((&raw const (*rs).dwSize).read() as usize) < size {
            return 0;
        }
        rs.write(RECONVERTSTRING {
            dwSize: size as u32,
            dwVersion: 0,
            dwStrLen: units.len() as u32,
            dwStrOffset: head as u32,
            dwCompStrLen: comp_len_u16,
            dwCompStrOffset: comp_offset_bytes,
            dwTargetStrLen: target_len_u16,
            dwTargetStrOffset: target_offset_bytes,
        });
        let out = rs.cast::<u8>().add(head).cast::<u16>();
        std::ptr::copy_nonoverlapping(units.as_ptr(), out, units.len());
        out.add(units.len()).write(0);
    }
    size as LRESULT
}

/// Answers `IMR_QUERYCHARPOSITION` by populating `IMECHARPOSITION` (`pt`, `cLineHeight`,
/// `rcDocument`) in screen pixels from the window's synced logical IME caret/clause rect.
/// Returns `1` on success and `0` when the buffer is invalid or client geometry cannot be read.
unsafe fn query_char_position(
    hwnd: HWND,
    area: [f32; 4],
    fallback_scale: f64,
    pos: *mut IMECHARPOSITION,
) -> LRESULT {
    if pos.is_null() || !pos.is_aligned() {
        return 0;
    }
    let expected_size = std::mem::size_of::<IMECHARPOSITION>() as u32;
    // SAFETY: `pos` is non-null, aligned, and points to the caller's `IMECHARPOSITION` header
    // whose leading `dwSize` field states the caller's buffer size in bytes.
    let caller_size = unsafe { (&raw const (*pos).dwSize).read() };
    if caller_size < expected_size {
        return 0;
    }
    let mut client = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: `hwnd` is this live window and `client` is a valid stack `RECT`.
    if unsafe { GetClientRect(hwnd, &mut client) } == 0 {
        return 0;
    }
    let mut origin = POINT { x: 0, y: 0 };
    // SAFETY: `hwnd` is this live window and `origin` is a valid stack `POINT`.
    if unsafe { ClientToScreen(hwnd, &mut origin) } == 0 {
        return 0;
    }
    // SAFETY: `GetDpiForWindow` returns this window's DPI (`96` = `1.0`) or `0` on failure.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let scale = super::windows_dpi_scale(dpi, fallback_scale);
    let Some(mapped) = super::windows_ime_char_position(
        area,
        scale,
        [client.left, client.top, client.right, client.bottom],
        [origin.x, origin.y],
    ) else {
        return 0;
    };
    // SAFETY: `caller_size >= size_of::<IMECHARPOSITION>()` was verified above; preserve
    // caller-supplied `dwSize` and `dwCharPos` while writing the output geometry fields.
    unsafe {
        (&raw mut (*pos).pt).write(POINT {
            x: mapped.pt[0],
            y: mapped.pt[1],
        });
        (&raw mut (*pos).cLineHeight).write(mapped.line_height);
        (&raw mut (*pos).rcDocument).write(RECT {
            left: mapped.document[0],
            top: mapped.document[1],
            right: mapped.document[2],
            bottom: mapped.document[3],
        });
    }
    1
}
