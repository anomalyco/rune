//! Telling the platform's input method that Rune ended a composition itself (a blur, a click,
//! the window going inactive): the field already wrote what it showed, so the input method
//! drops its own copy rather than carry it into the next field. winit only switches the input
//! method off and on, which leaves the composition in Windows' input context and in AppKit's.
//! And what winit's input method handling leaves out: clauses and reconversion (`windows`,
//! `macos`).

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "macos")]
pub(crate) use macos::{sync, take_clauses, take_direct_commit, take_select};
#[cfg(target_os = "windows")]
pub(crate) use windows::{sync, take_clauses, take_select};

/// Text an input method inserted directly without marked text during the current key press,
/// when the platform drops it and emits the raw key instead (macOS).
#[cfg(not(target_os = "macos"))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn take_direct_commit(_window: &winit::window::Window) -> Option<String> { None }

/// macOS device-dependent modifier masks from IOKit's `IOLLEvent.h` (`NX_DEVICELALTKEYMASK` and
/// `NX_DEVICERALTKEYMASK`), matching winit's `lalt_pressed` / `ralt_pressed`.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) const NX_DEVICELALTKEYMASK: usize = 0x0000_0020;
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) const NX_DEVICERALTKEYMASK: usize = 0x0000_0040;

/// Whether the active macOS `OptionAsAlt` mode treats the pressed Option key(s) in `flags_bits`
/// (from `NSEvent::modifierFlags().bits()`) as Alt rather than layout-composed text.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn option_as_alt_matches(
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
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) struct KeyDown {
    pub(crate) view: usize,
    pub(crate) chars: Option<String>,
    pub(crate) chars_ignoring_mods: Option<String>,
    pub(crate) ctrl: bool,
    pub(crate) cmd: bool,
    pub(crate) alt: bool,
    pub(crate) option_as_alt: bool,
}

/// Decides whether an `insertText:replacementRange:` call without marked text during `key_down`
/// is text the input method substituted for the key (such as full-width CJK punctuation `，`
/// for `,`) and should be committed as `Ime::Commit` instead of falling through as the raw
/// `KeyboardInput`.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) fn should_direct_commit(
    key_down: &KeyDown,
    has_marked_text: bool,
    inserted: &str,
) -> bool {
    if has_marked_text || inserted.is_empty() || inserted.chars().any(char::is_control) {
        return false;
    }
    if key_down.ctrl || key_down.cmd || (key_down.alt && key_down.option_as_alt) {
        return false;
    }
    if key_down.chars.as_deref() == Some(inserted) {
        return false;
    }
    if key_down.alt && key_down.chars_ignoring_mods.as_deref() == Some(inserted) {
        return false;
    }
    true
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
struct ActiveKeyDown {
    key_down: KeyDown,
    commit: Option<String>,
}

/// Tracks active `keyDown:` calls on macOS so an `insertText:replacementRange:` without marked
/// text that substitutes the key's characters is handed to the matching `KeyboardInput` press
/// as `Ime::Commit` and never leaks across views or keypresses.
#[derive(Default)]
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(crate) struct DirectCommit {
    stack: Vec<ActiveKeyDown>,
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
impl DirectCommit {
    pub(crate) const fn new() -> Self {
        Self { stack: Vec::new() }
    }

    pub(crate) fn begin(&mut self, key_down: KeyDown) {
        self.stack.push(ActiveKeyDown { key_down, commit: None });
    }

    pub(crate) fn record_insert(&mut self, view: usize, has_marked_text: bool, inserted: &str) {
        let Some(active) = self.stack.last_mut().filter(|a| a.key_down.view == view) else { return };
        if !should_direct_commit(&active.key_down, has_marked_text, inserted) { return; }
        match &mut active.commit {
            Some(existing) => existing.push_str(inserted),
            None => active.commit = Some(inserted.to_owned()),
        }
    }

    pub(crate) fn take(&mut self, view: usize) -> Option<String> {
        self.stack.last_mut().filter(|a| a.key_down.view == view)?.commit.take()
    }

    pub(crate) fn end(&mut self) {
        self.stack.pop();
    }
}

/// Publishes the focused field's text for the input method (reconversion). On Wayland and X11
/// winit gives the input method no text to read (text-input-v3's surrounding text, XIM's
/// string conversion), and the web's field holds its own.
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub(crate) fn sync(_window: &winit::window::Window, _text: Option<crate::edit::ImeText>) {}

/// The clauses the platform gave composition `preedit`: none where winit doesn't pass them.
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub(crate) fn take_clauses(_window: &winit::window::Window, _preedit: &str) -> Vec<crate::edit::Clause> { Vec::new() }

/// A reconversion's range of the field's text.
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub(crate) fn take_select(_window: &winit::window::Window) -> Option<std::ops::Range<usize>> { None }

/// Drops the window's open composition, if any.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
pub(crate) fn cancel(window: &winit::window::Window) {
    use windows_sys::Win32::UI::Input::Ime::{CPS_CANCEL, ImmGetContext, ImmNotifyIME, ImmReleaseContext, NI_COMPOSITIONSTR};
    let Some(hwnd) = super::win32::hwnd(window) else { return };
    // SAFETY: `hwnd` is this thread's live window; a context it hands out is released here.
    unsafe {
        let himc = ImmGetContext(hwnd);
        if himc.is_null() { return; }
        ImmNotifyIME(himc, NI_COMPOSITIONSTR, CPS_CANCEL, 0);
        ImmReleaseContext(hwnd, himc);
    }
}

/// Drops the window's open composition, if any.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub(crate) fn cancel(window: &winit::window::Window) {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(handle) = window.window_handle() else { return };
    let RawWindowHandle::AppKit(h) = handle.as_raw() else { return };
    // SAFETY: `ns_view` is the window's live content view on the main thread; `inputContext`
    // returns it or nil, and `discardMarkedText` takes no arguments.
    unsafe {
        let view = h.ns_view.as_ptr().cast::<objc2::runtime::AnyObject>();
        // Nothing is marked in a view no input method is composing in. Asking the input context
        // to drop it anyway starts AppKit's text input services for a window of the app in
        // front: about 15,000 µs, in a new window's first frame.
        let responds: objc2::runtime::Bool = objc2::msg_send![view, respondsToSelector: objc2::sel!(hasMarkedText)];
        if responds.as_bool() {
            let marked: objc2::runtime::Bool = objc2::msg_send![view, hasMarkedText];
            if !marked.as_bool() { return; }
        }
        let context: *mut objc2::runtime::AnyObject = objc2::msg_send![view, inputContext];
        if !context.is_null() {
            let () = objc2::msg_send![context, discardMarkedText];
        }
    }
}

/// Linux (Wayland and X11): winit ends the input method when turned off; also reset XKB
/// dead-key compose state so a pending dead key never carries across focus changes or blur.
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) fn cancel(window: &winit::window::Window) {
    window.reset_dead_keys();
}

/// Other non-Windows/macOS targets (iOS, Android, web) end composition when focus leaves.
#[cfg(not(any(target_os = "windows", target_os = "macos", all(unix, not(target_os = "ios"), not(target_os = "android")))))]
pub(crate) fn cancel(_window: &winit::window::Window) {}

/// Whether a Windows primary language ID (`PRIMARYLANGID(LOWORD(hkl))`) belongs to a
/// right-to-left keyboard layout, matching Chrome's `IsRTLPrimaryLangID`
/// (`ui/base/ime/win/input_method_win_base.cc`).
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) fn is_rtl_primary_lang_id(lang: u16) -> bool {
    const LANG_ARABIC: u16 = 0x01;
    const LANG_HEBREW: u16 = 0x0d;
    const LANG_URDU: u16 = 0x20;
    const LANG_PERSIAN: u16 = 0x29;
    const LANG_SYRIAC: u16 = 0x5a;
    const LANG_UIGHUR: u16 = 0x80;
    matches!(lang, LANG_ARABIC | LANG_HEBREW | LANG_URDU | LANG_PERSIAN | LANG_SYRIAC | LANG_UIGHUR)
}

/// Maps a UTF-16 code-unit offset in `text` to a valid UTF-8 byte boundary, snapping down to the
/// scalar's start if `units` lands in the middle of a surrogate pair and clamping at `text.len()`.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) fn utf16_to_utf8_floor(text: &str, units: usize) -> usize {
    let mut seen = 0usize;
    for (byte, ch) in text.char_indices() {
        if seen >= units {
            return byte;
        }
        let next = seen + ch.len_utf16();
        if units < next {
            return byte;
        }
        seen = next;
    }
    text.len()
}

/// Maps a UTF-16 code-unit offset in `text` to a valid UTF-8 byte boundary, snapping up to the
/// scalar's end if `units` lands in the middle of a surrogate pair and clamping at `text.len()`.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) fn utf16_to_utf8_ceil(text: &str, units: usize) -> usize {
    let mut seen = 0usize;
    for (byte, ch) in text.char_indices() {
        if seen >= units {
            return byte;
        }
        let next = seen + ch.len_utf16();
        if units < next {
            return byte + ch.len_utf8();
        }
        seen = next;
    }
    text.len()
}

/// Maps a UTF-8 byte offset in `text` to its UTF-16 code-unit offset, snapping down if
/// `byte_offset` falls inside a multi-byte UTF-8 sequence and clamping at `text.len()`.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) fn utf8_to_utf16_offset(text: &str, byte_offset: usize) -> usize {
    let mut units = 0usize;
    for (byte, ch) in text.char_indices() {
        if byte >= byte_offset || byte + ch.len_utf8() > byte_offset {
            return units;
        }
        units += ch.len_utf16();
    }
    units
}

/// Converts a Windows `IMR_CONFIRMRECONVERTSTRING` `(dwCompStrOffset, dwCompStrLen)` pair
/// (UTF-16 byte offset from string start and UTF-16 code-unit length) into a valid UTF-8 byte
/// range relative to `base_start`, keeping surrogate pairs intact.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) fn confirm_reconvert_range(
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
    let total_u16 = text.encode_utf16().count();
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
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) fn parse_windows_clauses(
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
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
pub(crate) fn reconvert_utf16_range(text: &crate::edit::ImeText, feed: bool) -> (u32, u32) {
    let unit = |byte: usize| utf8_to_utf16_offset(&text.text, byte) as u32;
    let (a, b) = match (feed, &text.selection) {
        (true, s) => (unit(s.end), unit(s.end)),
        (false, s) if !s.is_empty() => (unit(s.start), unit(s.end)),
        (false, s) => {
            let w = text.word_at(s.start);
            (unit(w.start), unit(w.end))
        }
    };
    let b = b.max(a);
    (a, b - a)
}

/// Whether the system has a right-to-left keyboard layout installed (Windows only, matching
/// Chrome's `IsRTLKeyboardLayoutInstalled`). Always false on other platforms.
pub(crate) fn has_rtl_keyboard_layout() -> bool {
    #[cfg(target_os = "windows")]
    { windows::has_rtl_keyboard_layout() }
    #[cfg(not(target_os = "windows"))]
    { false }
}

#[cfg(test)]
#[path = "ime_tests.rs"]
mod tests;
