//! Windows active keyboard input source and focused-field IMM32 conversion mode monitor.
//!
//! Refreshes on `WM_INPUTLANGCHANGE`, `WM_IME_NOTIFY` (`IMN_SETCONVERSIONMODE` /
//! `IMN_SETOPENSTATUS`), window/field focus changes, and `Shift`/`CapsLock` key transitions.

#![allow(unsafe_code)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use rune_win32::Win32::Globalization::LCIDToLocaleName;
use rune_win32::Win32::UI::Input::Ime::{
    IME_CMODE_NATIVE, IME_CONVERSION_MODE, IME_SENTENCE_MODE, ImmGetContext,
    ImmGetConversionStatus, ImmGetOpenStatus, ImmIsIME, ImmReleaseContext,
};
use rune_win32::Win32::UI::Input::KeyboardAndMouse::{GetFocus, GetKeyboardLayout};
use winit::event_loop::EventLoopProxy;

use crate::window::WakeEvent;
use crate::{InputConversionMode, InputSource};

const _: () = assert!(IME_CMODE_NATIVE == super::WINDOWS_IME_CMODE_NATIVE);

/// `LOCALE_NAME_MAX_LENGTH` in `winnls.h` (including trailing NUL).
const LOCALE_NAME_MAX_LENGTH: usize = 85;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static DIRTY: AtomicBool = AtomicBool::new(false);
static WAKE: Mutex<Option<EventLoopProxy<WakeEvent>>> = Mutex::new(None);

#[inline]
pub(super) fn mark_dirty_in_turn() {
    if ACTIVE.load(Ordering::Acquire) {
        DIRTY.store(true, Ordering::Release);
    }
}

pub(super) fn notify_dirty() {
    if !ACTIVE.load(Ordering::Acquire) {
        return;
    }
    if !DIRTY.swap(true, Ordering::AcqRel) {
        let proxy = WAKE.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(proxy) = proxy {
            proxy.send_event(WakeEvent::InputSourceChanged).ok();
        }
    }
}

pub(super) struct Win32InputSourceWatch;

impl Win32InputSourceWatch {
    pub(super) fn new(proxy: EventLoopProxy<WakeEvent>) -> (Self, InputSource) {
        *WAKE.lock().unwrap_or_else(|e| e.into_inner()) = Some(proxy);
        DIRTY.store(false, Ordering::Release);
        ACTIVE.store(true, Ordering::Release);
        (Self, query())
    }

    pub(super) fn poll(&self) -> Option<InputSource> {
        DIRTY.swap(false, Ordering::AcqRel).then(query)
    }

    pub(super) fn refresh(&self) -> InputSource {
        DIRTY.store(false, Ordering::Release);
        query()
    }
}

impl Drop for Win32InputSourceWatch {
    fn drop(&mut self) {
        ACTIVE.store(false, Ordering::Release);
        DIRTY.store(false, Ordering::Release);
        *WAKE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

fn query() -> InputSource {
    // SAFETY: `GetKeyboardLayout(0)` queries the calling UI thread's active `HKL`.
    let hkl = unsafe { GetKeyboardLayout(0) };
    let raw_hkl = hkl.addr();
    if raw_hkl == 0 {
        return InputSource::UNKNOWN;
    }
    let source_id = super::format_windows_hkl(raw_hkl);
    let lang_id = (raw_hkl as u32) & 0xffff;
    let language = locale_name_for_lcid(lang_id);
    // SAFETY: `ImmIsIME` accepts any `HKL` returned by `GetKeyboardLayout`.
    let uses_ime =
        unsafe { ImmIsIME(hkl) } != 0 || crate::input::host_events::windows_hkl_is_cjk(raw_hkl);
    let conversion_mode = if uses_ime {
        query_focused_conversion_mode()
    } else {
        InputConversionMode::Unknown
    };
    let mut out = InputSource::new()
        .with_source_id(source_id)
        .with_uses_ime(uses_ime)
        .with_conversion_mode(conversion_mode);
    out.language = language;
    out
}

fn locale_name_for_lcid(lcid: u32) -> Option<String> {
    if lcid == 0 {
        return None;
    }
    let mut buf = [0u16; LOCALE_NAME_MAX_LENGTH];
    // SAFETY: `buf` is a valid writable UTF-16 buffer of `buf.len()` code units.
    let len = unsafe { LCIDToLocaleName(lcid, buf.as_mut_ptr(), buf.len() as i32, 0) };
    if len <= 1 {
        return None;
    }
    let count = (len as usize - 1).min(buf.len());
    let name = String::from_utf16_lossy(&buf[..count]);
    super::normalize_bcp47(&name)
}

fn query_focused_conversion_mode() -> InputConversionMode {
    // SAFETY: `GetFocus` queries the calling UI thread's focused window handle (or null).
    let hwnd = unsafe { GetFocus() };
    if hwnd.is_null() {
        return InputConversionMode::Unknown;
    }
    // SAFETY: `hwnd` belongs to the calling thread; `ImmGetContext` returns null when no `HIMC` is
    // associated (e.g. no editable field focused), and any non-null handle is released below.
    let himc = unsafe { ImmGetContext(hwnd) };
    if himc.is_null() {
        return InputConversionMode::Unknown;
    }
    // SAFETY: `himc` is a live input context obtained from `ImmGetContext(hwnd)`.
    let open = unsafe { ImmGetOpenStatus(himc) } != 0;
    let mut conv: IME_CONVERSION_MODE = 0;
    let mut sentence: IME_SENTENCE_MODE = 0;
    let got_status = if open {
        // SAFETY: `himc` is live and `conv`/`sentence` are valid aligned out-pointers.
        unsafe { ImmGetConversionStatus(himc, &raw mut conv, &raw mut sentence) != 0 }
    } else {
        false
    };
    // SAFETY: balances `ImmGetContext(hwnd)` above.
    unsafe {
        ImmReleaseContext(hwnd, himc);
    }
    super::decode_imm_conversion(open, got_status, conv)
}
