//! Telling the platform's input method that Rune ended a composition itself (a blur, a click,
//! the window going inactive): the field already wrote what it showed, so the input method
//! drops its own copy rather than carry it into the next field. winit only switches the input
//! method off and on, which leaves the composition in Windows' input context and in AppKit's.
//! And what winit's input method handling leaves out: clauses and reconversion (`windows`,
//! `macos`).

#![cfg_attr(not(feature = "text-edit"), allow(dead_code, unused_imports))]

#[cfg(target_os = "macos")]
#[doc(hidden)] pub mod macos;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub mod windows;
#[cfg(target_os = "macos")]
#[doc(hidden)] pub use macos::{sync, take_clauses, take_dead_key_preedit, take_direct_commit, take_select};
#[cfg(target_os = "windows")]
#[doc(hidden)] pub use windows::{
    install, sync, sync_cursor_area, take_clauses, take_composition, take_layout_changed,
    take_os_detached, take_select,
};

/// Publishes the focused field's logical cursor area and fallback scale factor for Windows
/// `IMR_QUERYCHARPOSITION` screen-coordinate queries. No-op on other platforms.
#[cfg(not(any(target_os = "windows", target_os = "ios", target_os = "android")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn sync_cursor_area(_window: &winit::window::Window, _area: Option<([f32; 4], f64)>) {}

/// Text an input method inserted directly without marked text during the current key press,
/// when the platform drops it and emits the raw key instead (macOS).
#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "android")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn take_direct_commit(_window: &winit::window::Window) -> Option<String> { None }

/// Deferred IME preedit paired with a macOS Option dead-key press so key handlers can claim the
/// press before composition begins. Always `None` off macOS.
#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "android")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn take_dead_key_preedit(_window: &winit::window::Window) -> Option<crate::edit::Ime> { None }

/// Non-`noop:` AppKit `doCommandBySelector:` selector names recorded during the current
/// `keyDown:`'s `interpretKeyEvents:` pass for `window`, once. Empty off macOS.
#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn take_key_commands(window: &winit::window::Window) -> Vec<String> {
    use winit::platform::macos::WindowExtMacOS;
    window.take_key_commands()
}

/// Non-`noop:` AppKit `doCommandBySelector:` selector names recorded during the current
/// `keyDown:`'s `interpretKeyEvents:` pass for `window`, once. Empty off macOS.
#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "android")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn take_key_commands(_window: &winit::window::Window) -> Vec<String> { Vec::new() }

/// macOS device-dependent modifier masks from IOKit's `IOLLEvent.h` (`NX_DEVICELALTKEYMASK` and
/// `NX_DEVICERALTKEYMASK`), matching winit's `lalt_pressed` / `ralt_pressed`.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub const NX_DEVICELALTKEYMASK: usize = 0x0000_0020;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub const NX_DEVICERALTKEYMASK: usize = 0x0000_0040;

/// Whether the active macOS `OptionAsAlt` mode treats the pressed Option key(s) in `flags_bits`
/// (from `NSEvent::modifierFlags().bits()`) as Alt rather than layout-composed text.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn option_as_alt_matches(
    mode: crate::OptionAsAlt,
    alt_pressed: bool,
    flags_bits: usize,
) -> bool {
    if !alt_pressed {
        return false;
    }
    match mode {
        crate::OptionAsAlt::None => false,
        crate::OptionAsAlt::Left => flags_bits & NX_DEVICELALTKEYMASK != 0,
        crate::OptionAsAlt::Right => flags_bits & NX_DEVICERALTKEYMASK != 0,
        crate::OptionAsAlt::Both => true,
    }
}

/// Key-down context captured while macOS `WinitView::keyDown:` runs `interpretKeyEvents:`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub struct KeyDown {
    #[doc(hidden)] pub view: usize,
    #[doc(hidden)] pub chars: Option<String>,
    #[doc(hidden)] pub chars_ignoring_mods: Option<String>,
    #[doc(hidden)] pub ctrl: bool,
    #[doc(hidden)] pub cmd: bool,
    #[doc(hidden)] pub alt: bool,
    #[doc(hidden)] pub option_as_alt: bool,
}

/// Decides whether an `insertText:replacementRange:` call without marked text during `key_down`
/// is text the input method substituted for the key (such as full-width CJK punctuation `，`
/// for `,`) or non-alphabetic, non-whitespace layout output produced under `Ctrl` that differs
/// from `charactersIgnoringModifiers` (such as `Ctrl+Option+,` / `Ctrl+Option+.` on the Russian
/// layout), and should be committed as `Ime::Commit` instead of falling through as the raw
/// `KeyboardInput`.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn should_direct_commit(
    key_down: &KeyDown,
    has_marked_text: bool,
    inserted: &str,
    has_replacement_range: bool,
) -> bool {
    if has_marked_text || inserted.is_empty() || inserted.chars().any(char::is_control) {
        return false;
    }
    if key_down.cmd || (key_down.alt && key_down.option_as_alt) {
        return false;
    }
    if key_down.ctrl {
        return key_down.chars_ignoring_mods.as_deref().is_some_and(|ign| ign != inserted)
            && !inserted.chars().all(|c| c.is_alphabetic() || c.is_whitespace());
    }
    if has_replacement_range {
        return true;
    }
    if key_down.chars.as_deref() == Some(inserted) {
        return false;
    }
    if key_down.alt && key_down.chars_ignoring_mods.as_deref() == Some(inserted) {
        return false;
    }
    true
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub struct ActiveKeyDown {
    key_down: KeyDown,
    #[doc(hidden)] pub commit: Option<String>,
}

/// Tracks active `keyDown:` calls on macOS so an `insertText:replacementRange:` without marked
/// text that substitutes the key's characters is handed to the matching `KeyboardInput` press
/// as `Ime::Commit` and never leaks across views or keypresses.
#[derive(Default)]
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub struct DirectCommit {
    #[doc(hidden)] pub stack: Vec<ActiveKeyDown>,
}

#[cfg(any(test, feature = "test-hooks"))]
impl DirectCommit {
    #[doc(hidden)] pub const fn new() -> Self {
        Self { stack: Vec::new() }
    }

    #[doc(hidden)] pub fn begin(&mut self, key_down: KeyDown) {
        self.stack.push(ActiveKeyDown { key_down, commit: None });
    }

    #[doc(hidden)] pub fn record_insert(&mut self, view: usize, has_marked_text: bool, inserted: &str) {
        let Some(active) = self.stack.last_mut().filter(|a| a.key_down.view == view) else { return };
        if !should_direct_commit(&active.key_down, has_marked_text, inserted, false) { return; }
        match &mut active.commit {
            Some(existing) => existing.push_str(inserted),
            None => active.commit = Some(inserted.to_owned()),
        }
    }

    #[doc(hidden)] pub fn take(&mut self, view: usize) -> Option<String> {
        self.stack.last_mut().filter(|a| a.key_down.view == view)?.commit.take()
    }

    #[doc(hidden)] pub fn end(&mut self) {
        self.stack.pop();
    }
}

/// Publishes the focused field's text for the input method (reconversion). On Wayland and X11
/// winit gives the input method no text to read (text-input-v3's surrounding text, XIM's
/// string conversion), and the web's field holds its own.
#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn sync(_window: &winit::window::Window, _text: Option<crate::edit::ImeText>) {}

/// The clauses the platform gave composition `preedit`: none where winit doesn't pass them.
#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn take_clauses(_window: &winit::window::Window, _preedit: &str) -> Vec<crate::edit::Clause> { Vec::new() }

/// The clauses and optional caret byte offset the platform gave composition `preedit`.
#[cfg(not(any(target_os = "windows", target_os = "ios", target_os = "android")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn take_composition(
    window: &winit::window::Window,
    preedit: &str,
) -> (Vec<crate::edit::Clause>, Option<usize>) {
    (take_clauses(window, preedit), None)
}

/// A reconversion's range of the field's text.
#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn take_select(_window: &winit::window::Window) -> Option<std::ops::Range<usize>> { None }

/// Effect returned by [`MacosImeSlot`] telling the macOS backend how to update winit's
/// process-global `ime_text` thread-locals (`TEXT`, `CLAUSES`, `REPLACEMENT`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub enum MacosImeSyncOp {
    /// Leave winit's global `ime_text` thread-locals untouched.
    Ignore,
    /// Publish this key view's paragraph into `ime_text::TEXT`.
    Set {
        text: String,
        selection: std::ops::Range<usize>,
        /// Drain any unconsumed `CLAUSES` and `REPLACEMENT` left behind by a previous owner view.
        owner_changed: bool,
    },
    /// Clear `ime_text::TEXT` and drain any unconsumed `REPLACEMENT`.
    Clear {
        /// Also drain `CLAUSES` when ownership moved away from a previous view or the owner lost
        /// focus; stays `false` when the same key view clears `TEXT` mid-composition.
        clear_clauses: bool,
    },
}

/// Ownership state of winit's process-global macOS `ime_text` thread-locals (`TEXT`, `CLAUSES`,
/// `REPLACEMENT`) and the owner's byte start offset in its field.
///
/// Unfocused windows still repaint (animations, timers, state updates) and call `sync(window, None)`.
/// Tracking which `NSView` pointer currently holds the slot keeps background repaints, stale focus
/// events, and out-of-order blurs from wiping or stealing the key window's surrounding text,
/// reconversion offset, clauses, or replacement range.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub enum MacosImeSlot {
    /// No view currently owns published text or active-composition clauses.
    #[default]
    Idle,
    /// `view` is the active key view with no currently published `TEXT` (for example, a non-text
    /// element, a secure field, or an open composition where `RuntimeCore::ime_text()` is `None`).
    ActiveNoText { view: usize },
    /// `view` is the active key view and owns the published `TEXT` starting at `start` bytes.
    Published { view: usize, start: usize },
}

#[cfg(any(test, feature = "test-hooks"))]
impl MacosImeSlot {
    const fn active_view(self) -> Option<usize> {
        match self {
            Self::Idle => None,
            Self::ActiveNoText { view } | Self::Published { view, .. } => Some(view),
        }
    }

    #[doc(hidden)] pub fn sync(
        &mut self,
        view: usize,
        is_key: bool,
        text: Option<crate::edit::ImeText>,
    ) -> MacosImeSyncOp {
        if !is_key {
            return self.release(view);
        }
        match text {
            Some(t) => {
                let owner_changed = self.active_view().is_some_and(|prev| prev != view);
                *self = Self::Published { view, start: t.start };
                MacosImeSyncOp::Set {
                    text: t.text,
                    selection: t.selection,
                    owner_changed,
                }
            }
            None => match *self {
                Self::Idle => {
                    *self = Self::ActiveNoText { view };
                    MacosImeSyncOp::Ignore
                }
                Self::ActiveNoText { view: owner } if owner == view => MacosImeSyncOp::Ignore,
                Self::Published { view: owner, .. } if owner == view => {
                    *self = Self::ActiveNoText { view };
                    MacosImeSyncOp::Clear { clear_clauses: false }
                }
                Self::ActiveNoText { .. } | Self::Published { .. } => {
                    *self = Self::ActiveNoText { view };
                    MacosImeSyncOp::Clear { clear_clauses: true }
                }
            },
        }
    }

    #[doc(hidden)] pub fn release(&mut self, view: usize) -> MacosImeSyncOp {
        if self.active_view() == Some(view) {
            *self = Self::Idle;
            MacosImeSyncOp::Clear { clear_clauses: true }
        } else {
            MacosImeSyncOp::Ignore
        }
    }

    #[doc(hidden)] pub const fn select_start(self, view: usize) -> Option<usize> {
        match self {
            Self::Published { view: owner, start } if owner == view => Some(start),
            _ => None,
        }
    }

    #[doc(hidden)] pub const fn can_take_clauses(self, view: usize, is_key: bool) -> bool {
        match self {
            Self::Idle => is_key,
            Self::ActiveNoText { view: owner } | Self::Published { view: owner, .. } => owner == view,
        }
    }
}

/// Whether Windows `ime::cancel` for `window_hwnd` may touch the calling thread's shared default
/// `HIMC` (`IACE_DEFAULT`): only when `window_hwnd` is non-null and holds this thread's keyboard
/// focus (`GetFocus() == hwnd`).
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const fn windows_should_cancel_ime(focused_hwnd: isize, window_hwnd: isize) -> bool {
    window_hwnd != 0 && focused_hwnd == window_hwnd
}

/// Win32 `WM_IME_COMPOSITION` `lParam` bit flags matching `rune_win32::Win32::UI::Input::Ime`.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const WINDOWS_GCS_COMPSTR: u32 = 0x0008;
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const WINDOWS_GCS_COMPATTR: u32 = 0x0010;
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const WINDOWS_GCS_COMPCLAUSE: u32 = 0x0020;
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const WINDOWS_GCS_CURSORPOS: u32 = 0x0080;
/// Win32 primary language ID `LANG_KOREAN` (`0x12`).
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const WINDOWS_LANG_KOREAN: u16 = 0x12;

/// Whether a Win32 `WM_IME_COMPOSITION` `lParam` carries any preedit text, caret, attribute, or
/// clause update (`GCS_COMPSTR | GCS_CURSORPOS | GCS_COMPATTR | GCS_COMPCLAUSE`).
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const fn windows_composition_has_preedit_update(lparam: isize) -> bool {
    const MASK: u32 = WINDOWS_GCS_COMPSTR
        | WINDOWS_GCS_CURSORPOS
        | WINDOWS_GCS_COMPATTR
        | WINDOWS_GCS_COMPCLAUSE;
    (lparam as u32 & MASK) != 0
}

/// Win32 `WM_IME_NOTIFY` candidate notification commands and `WM_IME_REQUEST`
/// `IMR_QUERYCHARPOSITION` matching `rune_win32::Win32::UI::Input::Ime`.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const WINDOWS_IMN_CHANGECANDIDATE: u32 = 0x0003;
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const WINDOWS_IMN_CLOSECANDIDATE: u32 = 0x0004;
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const WINDOWS_IMN_OPENCANDIDATE: u32 = 0x0005;
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const WINDOWS_IMR_QUERYCHARPOSITION: u32 = 0x0006;

/// Screen-pixel geometry written into Win32 `IMECHARPOSITION` in response to
/// `WM_IME_REQUEST` (`IMR_QUERYCHARPOSITION`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub struct WindowsImeCharPosition {
    /// Top-left corner of the active character/caret in screen pixels (`IMECHARPOSITION::pt`).
    #[doc(hidden)] pub pt: [i32; 2],
    /// Active line height in physical pixels (`IMECHARPOSITION::cLineHeight`, at least `1`).
    #[doc(hidden)] pub line_height: u32,
    /// Editable client area in screen pixels (`IMECHARPOSITION::rcDocument`: `[left, top, right, bottom]`).
    #[doc(hidden)] pub document: [i32; 4],
}

/// Resolves the live DPI scale factor for a Win32 window from `GetDpiForWindow(hwnd)` (`96` = `1.0`),
/// falling back to `fallback_scale` when `dpi == 0` and to `1.0` if the fallback is invalid.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn windows_dpi_scale(dpi: u32, fallback_scale: f64) -> f64 {
    if dpi > 0 {
        dpi as f64 / 96.0
    } else if fallback_scale.is_finite() && fallback_scale > 0.0 {
        fallback_scale
    } else {
        1.0
    }
}

/// Maps a synced logical IME caret/clause rectangle `[x, y, width, height]` (window points),
/// DPI `scale_factor`, physical `client_rect` (`[left, top, right, bottom]` from `GetClientRect`),
/// and `client_origin_screen` (`[x, y]` from `ClientToScreen(hwnd, (0, 0))`) to screen-pixel
/// `IMECHARPOSITION` coordinates. Returns `None` when inputs are non-finite or the client rect
/// is empty (for example while minimized).
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn windows_ime_char_position(
    area: [f32; 4],
    scale_factor: f64,
    client_rect: [i32; 4],
    client_origin_screen: [i32; 2],
) -> Option<WindowsImeCharPosition> {
    if !area.iter().all(|v| v.is_finite()) || !scale_factor.is_finite() || scale_factor <= 0.0 {
        return None;
    }
    let cl = client_rect[0].min(client_rect[2]);
    let ct = client_rect[1].min(client_rect[3]);
    let cr = client_rect[0].max(client_rect[2]);
    let cb = client_rect[1].max(client_rect[3]);
    if cl == cr || ct == cb {
        return None;
    }
    let phys_x = (area[0] as f64 * scale_factor).round() as i32;
    let phys_y = (area[1] as f64 * scale_factor).round() as i32;
    let phys_h = (area[3].max(0.0) as f64 * scale_factor).round() as i32;
    let line_height = phys_h.max(1) as u32;
    let clamped_x = phys_x.clamp(cl, cr);
    let clamped_y = phys_y.clamp(ct, cb);
    let [ox, oy] = client_origin_screen;
    Some(WindowsImeCharPosition {
        pt: [ox.saturating_add(clamped_x), oy.saturating_add(clamped_y)],
        line_height,
        document: [
            ox.saturating_add(cl),
            oy.saturating_add(ct),
            ox.saturating_add(cr),
            oy.saturating_add(cb),
        ],
    })
}

/// Drops the window's open composition, if any.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
#[doc(hidden)] pub fn cancel(window: &winit::window::Window) {
    use rune_win32::Win32::UI::Input::Ime::{
        CPS_CANCEL, GCS_COMPSTR, ImmGetCompositionStringW, ImmGetContext, ImmNotifyIME,
        ImmReleaseContext, NI_COMPOSITIONSTR,
    };
    use rune_win32::Win32::UI::Input::KeyboardAndMouse::GetFocus;
    let Some(hwnd) = super::win32::hwnd(window) else { return };
    windows::clear_composing(hwnd);
    // Vendored winit associates the calling thread's default shared `HIMC` (`IACE_DEFAULT`) with
    // every window, so canceling from an unfocused window drops the focused window's composition.
    // SAFETY: `GetFocus` takes no pointers and returns this thread's focused `HWND` (or null).
    let focused = unsafe { GetFocus() };
    if !windows_should_cancel_ime(focused as isize, hwnd as isize) {
        return;
    }
    // SAFETY: `hwnd` is this thread's live, focused window; a context it hands out is released here.
    unsafe {
        let himc = ImmGetContext(hwnd);
        if himc.is_null() { return; }
        // Mirror macOS's `hasMarkedText` guard: skip the IMM32/TSF cancel IPC when no
        // composition string is open (negative values are `IMM_ERROR_*`).
        if ImmGetCompositionStringW(himc, GCS_COMPSTR, std::ptr::null_mut(), 0) > 0 {
            ImmNotifyIME(himc, NI_COMPOSITIONSTR, CPS_CANCEL, 0);
        }
        ImmReleaseContext(hwnd, himc);
    }
}

/// Drops the window's open composition, if any.
#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn cancel(window: &winit::window::Window) {
    macos::cancel(window);
}

/// Linux (Wayland and X11): winit ends the input method when turned off; also reset XKB
/// dead-key compose state so a pending dead key never carries across focus changes or blur.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub fn cancel(window: &winit::window::Window) {
    window.reset_dead_keys();
}

/// Other non-Windows/macOS targets (web) end composition when focus leaves.
#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "ios", target_os = "android", unix)))]
#[doc(hidden)] pub fn cancel(_window: &winit::window::Window) {}

/// Whether a Windows primary language ID (`PRIMARYLANGID(LOWORD(hkl))`) belongs to a
/// right-to-left keyboard layout, matching Chrome's `IsRTLPrimaryLangID`
/// (`ui/base/ime/win/input_method_win_base.cc`).
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn is_rtl_primary_lang_id(lang: u16) -> bool {
    const LANG_ARABIC: u16 = 0x01;
    const LANG_HEBREW: u16 = 0x0d;
    const LANG_URDU: u16 = 0x20;
    const LANG_PERSIAN: u16 = 0x29;
    const LANG_SYRIAC: u16 = 0x5a;
    const LANG_UIGHUR: u16 = 0x80;
    matches!(lang, LANG_ARABIC | LANG_HEBREW | LANG_URDU | LANG_PERSIAN | LANG_SYRIAC | LANG_UIGHUR)
}

// The UTF-16 <-> UTF-8 conversions, shared with the iOS and Android bridges
// (`platform::text_offsets`), under the names Windows' IME code and its tests use.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code, unused_imports))]
#[doc(hidden)] pub use crate::platform::text_offsets::{
    byte_to_utf16 as utf8_to_utf16_offset, utf16_to_byte_ceil as utf16_to_utf8_ceil,
    utf16_to_byte_floor as utf16_to_utf8_floor,
};

/// Converts a Windows `IMR_CONFIRMRECONVERTSTRING` `(dwCompStrOffset, dwCompStrLen)` pair
/// (UTF-16 byte offset from string start and UTF-16 code-unit length) into a valid UTF-8 byte
/// range relative to `base_start`, keeping surrogate pairs intact.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn confirm_reconvert_range(
    text: &str,
    base_start: usize,
    comp_str_offset_bytes: u32,
    comp_str_len_units: u32,
) -> Option<std::ops::Range<usize>> {
    if !comp_str_offset_bytes.is_multiple_of(2) {
        return None;
    }
    let from_u16 = (comp_str_offset_bytes / 2) as usize;
    let to_u16 = from_u16.checked_add(comp_str_len_units as usize)?;
    let total_u16 = crate::platform::text_offsets::utf16_len(text);
    if to_u16 > total_u16 {
        return None;
    }
    let (start, end) = if from_u16 == to_u16 {
        let at = utf16_to_utf8_floor(text, from_u16);
        (at, at)
    } else {
        (utf16_to_utf8_floor(text, from_u16), utf16_to_utf8_ceil(text, to_u16))
    };
    Some(base_start.checked_add(start)?..base_start.checked_add(end)?)
}

/// Decodes Windows `GCS_COMPSTR` (UTF-16LE bytes), `GCS_COMPCLAUSE` (u32le UTF-16 code-unit
/// boundaries), and `GCS_COMPATTR` into UTF-8 `Clause` ranges, ensuring every clause endpoint
/// stays on a valid UTF-8 scalar boundary even when a surrogate pair sits at or before a boundary.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn parse_windows_clauses(
    comp_utf16le: &[u8],
    clause_u32le: &[u8],
    attr: &[u8],
    is_target_attr: impl Fn(u8) -> bool,
) -> Option<(String, Vec<crate::edit::Clause>)> {
    let units: Vec<u16> = comp_utf16le
        .as_chunks::<2>().0.iter()
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .collect();
    let text = String::from_utf16(&units).ok()?;
    let bounds: Vec<usize> = clause_u32le
        .as_chunks::<4>().0.iter()
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
        .collect();
    let clauses = bounds
        .windows(2)
        .filter(|w| w[0] < w[1] && w[1] <= units.len())
        .filter_map(|w| {
            let start = utf16_to_utf8_floor(&text, w[0]);
            let end = utf16_to_utf8_floor(&text, w[1]);
            if start >= end {
                return None;
            }
            let c = crate::edit::Clause::new(start..end);
            Some(if attr.get(w[0]).is_some_and(|&a| is_target_attr(a)) { c.target() } else { c })
        })
        .collect();
    Some((text, clauses))
}

/// Computes `(comp_start_u16, comp_len_u16)` for Windows `IMR_RECONVERTSTRING` / `IMR_DOCUMENTFEED`.
///
/// For `IMR_DOCUMENTFEED` (`feed == true`) while idle, returns the collapsed caret at
/// `selection.end`. For `IMR_RECONVERTSTRING` (`feed == false`), returns the exact selection in
/// UTF-16 code units—including `(unit(s.start), 0)` when collapsed—without expanding via `word_at`.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn reconvert_utf16_range(text: &crate::edit::ImeText, feed: bool) -> (u32, u32) {
    let unit = |byte: usize| utf8_to_utf16_offset(&text.text, byte) as u32;
    let s = &text.selection;
    let (a, b) = if feed {
        let end = unit(s.end);
        (end, end)
    } else {
        (unit(s.start), unit(s.end))
    };
    let b = b.max(a);
    (a, b - a)
}

#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
fn clamped_selection(text: &str, selection: &std::ops::Range<usize>) -> (usize, usize) {
    let a = crate::platform::text_offsets::clamp_char_boundary(text, selection.start);
    let b = crate::platform::text_offsets::clamp_char_boundary(text, selection.end);
    (a.min(b), a.max(b))
}

/// Decodes an even-length little-endian UTF-16 byte slice into a `String`.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn decode_windows_utf16le(bytes: &[u8]) -> Option<String> {
    let (chunks, rem) = bytes.as_chunks::<2>();
    if !rem.is_empty() {
        return None;
    }
    let units: Vec<u16> = chunks.iter().map(|b| u16::from_le_bytes(*b)).collect();
    String::from_utf16(&units).ok()
}

/// Builds the UTF-16 `IMR_DOCUMENTFEED` buffer plus `(comp_u16, target_u16)` `(start, len)`
/// ranges for `base`, splicing any non-empty `composing` preedit over `base.selection`.
/// When `target_clause` lies within `0..=comp.len()`, `target_u16` encodes that clause relative
/// to the spliced UTF-16 string; otherwise it falls back to `comp_u16`.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn document_feed_spliced(
    base: &crate::edit::ImeText,
    composing: Option<&str>,
    target_clause: Option<std::ops::Range<usize>>,
) -> (Vec<u16>, (u32, u32), (u32, u32)) {
    match composing {
        Some(comp) if !comp.is_empty() => {
            let (start, end) = clamped_selection(&base.text, &base.selection);
            let mut units: Vec<u16> = base.text[..start].encode_utf16().collect();
            let start_u16 = units.len() as u32;
            units.extend(comp.encode_utf16());
            let comp_len_u16 = (units.len() as u32).saturating_sub(start_u16);
            units.extend(base.text[end..].encode_utf16());
            let target = match target_clause {
                Some(r) if r.start <= r.end && r.end <= comp.len() => {
                    let ta = utf8_to_utf16_offset(comp, r.start) as u32;
                    let tb = (utf8_to_utf16_offset(comp, r.end) as u32).max(ta);
                    (start_u16 + ta, tb - ta)
                }
                _ => (start_u16, comp_len_u16),
            };
            (units, (start_u16, comp_len_u16), target)
        }
        _ => {
            let (start_u16, _) = reconvert_utf16_range(base, true);
            (base.text.encode_utf16().collect(), (start_u16, 0), (start_u16, 0))
        }
    }
}

/// Whether `WM_IME_COMPOSITION` should query `GCS_CURSORPOS`: true for every non-Korean preedit
/// update (including attribute-only and clause-only target navigation), false for `LANG_KOREAN`.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const fn windows_should_query_cursor(primary_lang_id: u16, lparam: isize) -> bool {
    primary_lang_id != WINDOWS_LANG_KOREAN && windows_composition_has_preedit_update(lparam)
}

/// Decodes a raw `ImmGetCompositionStringW(himc, GCS_CURSORPOS, ...)` UTF-16 offset into a UTF-8
/// byte offset within `text` for non-Korean layouts, flooring mid-surrogate offsets and clamping
/// out-of-bounds values to `text.len()`. Returns `None` for `LANG_KOREAN` or negative errors.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn windows_cursor_byte(
    text: &str,
    primary_lang_id: u16,
    cursor_raw: i32,
) -> Option<usize> {
    if primary_lang_id == WINDOWS_LANG_KOREAN || cursor_raw < 0 {
        return None;
    }
    Some(utf16_to_utf8_floor(text, cursor_raw as usize))
}

/// Overrides winit's preedit cursor with Windows' decoded `GCS_CURSORPOS` caret when platform
/// clauses are present, keeping `clauses` for underlines and `TextEdit::preedit_target`.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn windows_preedit_cursor(
    winit_cursor: Option<(usize, usize)>,
    clauses: &[crate::edit::Clause],
    cursor_byte: Option<usize>,
) -> Option<(usize, usize)> {
    match (clauses.is_empty(), cursor_byte) {
        (false, Some(c)) => Some((c, c)),
        _ => winit_cursor,
    }
}

/// Takes pending `(clauses, cursor_byte)` when `preedit` is non-empty and matches the stored
/// composition string. An empty `preedit` (such as the clearing `Preedit("", None)` emitted before
/// `Commit` on `GCS_RESULTSTR | GCS_COMPSTR`) returns empty immediately without consuming `slot`.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn take_windows_composition(
    slot: &mut Option<(String, Vec<crate::edit::Clause>, Option<usize>)>,
    preedit: &str,
) -> (Vec<crate::edit::Clause>, Option<usize>) {
    if preedit.is_empty() {
        return (Vec::new(), None);
    }
    match slot.take() {
        Some((text, clauses, cursor)) if text == preedit => (clauses, cursor),
        _ => (Vec::new(), None),
    }
}

/// Applies a Windows `IMR_CONFIRMRECONVERTSTRING` request to retained `text` and pending `select`,
/// updating `text.selection` to the confirmed local byte range and returning `true` only when
/// `text` is present and the range is valid.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn apply_windows_confirm_reconvert(
    text: &mut Option<crate::edit::ImeText>,
    select: &mut Option<std::ops::Range<usize>>,
    comp_str_offset_bytes: u32,
    comp_str_len_units: u32,
) -> bool {
    let Some(base) = text.as_mut() else {
        return false;
    };
    let Some(range) = confirm_reconvert_range(
        &base.text,
        base.start,
        comp_str_offset_bytes,
        comp_str_len_units,
    ) else {
        return false;
    };
    base.selection = (range.start - base.start)..(range.end - base.start);
    *select = Some(range);
    true
}

/// Updates retained `text` from a Windows `sync` call, keeping the base document only while a
/// composition is active in a focused non-secure field (`composing` and `has_cursor_area`).
/// Returns `true` when cleared so the caller clears pending `select` and `clauses`.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn apply_windows_sync(
    text: &mut Option<crate::edit::ImeText>,
    composing: &mut Option<String>,
    has_cursor_area: bool,
    next: Option<crate::edit::ImeText>,
) -> bool {
    if next.is_some() {
        *text = next;
        return false;
    }
    if composing.is_some() && has_cursor_area {
        return false;
    }
    *text = None;
    *composing = None;
    true
}

/// Advances a retained Windows `ImeText` across a non-empty `GCS_RESULTSTR` commit by replacing
/// `base.selection` with `result` and collapsing `base.selection` to the end of `result`.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn apply_windows_commit(text: &mut Option<crate::edit::ImeText>, result: &str) {
    if result.is_empty() {
        return;
    }
    let Some(base) = text.as_mut() else {
        return;
    };
    let (start, end) = clamped_selection(&base.text, &base.selection);
    base.text.replace_range(start..end, result);
    let caret = start + result.len();
    base.selection = caret..caret;
}

/// Clears active Windows composition state. When `keep_commit_select` is true and
/// `select_for_commit` was armed by a queued non-empty `GCS_RESULTSTR`, `select` is preserved
/// until `take_select` delivers it alongside `Commit`.
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn clear_windows_composition(
    composing: &mut Option<String>,
    clauses: &mut Option<(String, Vec<crate::edit::Clause>, Option<usize>)>,
    select: &mut Option<std::ops::Range<usize>>,
    select_for_commit: &mut bool,
    keep_commit_select: bool,
) {
    *composing = None;
    *clauses = None;
    if !(keep_commit_select && *select_for_commit) {
        *select = None;
        *select_for_commit = false;
    }
}

/// Whether the system has a right-to-left keyboard layout installed (Windows only, matching
/// Chrome's `IsRTLKeyboardLayoutInstalled`). Always false on other platforms.
#[doc(hidden)] pub fn has_rtl_keyboard_layout() -> bool {
    #[cfg(target_os = "windows")]
    { windows::has_rtl_keyboard_layout() }
    #[cfg(not(target_os = "windows"))]
    { false }
}
