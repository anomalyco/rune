use std::ffi::{c_void, OsString};
use std::os::windows::prelude::OsStringExt;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::Globalization::HIMC;
use windows_sys::Win32::UI::Input::Ime::{
    ImmAssociateContextEx, ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext,
    ImmSetCandidateWindow, ImmSetCompositionWindow, ATTR_TARGET_CONVERTED,
    ATTR_TARGET_NOTCONVERTED, CANDIDATEFORM, CFS_EXCLUDE, CFS_POINT, COMPOSITIONFORM, GCS_COMPATTR,
    GCS_COMPCLAUSE, GCS_COMPSTR, GCS_CURSORPOS, GCS_RESULTSTR, IACE_CHILDREN, IACE_DEFAULT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_IMMENABLED};

use crate::dpi::{Position, Size};
use crate::platform::windows::HWND;

pub struct ImeContext {
    hwnd: HWND,
    himc: HIMC,
}

impl ImeContext {
    pub unsafe fn current(hwnd: HWND) -> Self {
        let himc = unsafe { ImmGetContext(hwnd) };
        ImeContext { hwnd, himc }
    }

    pub unsafe fn get_composing_text_and_cursor(
        &self,
    ) -> Option<(String, Option<usize>, Option<usize>)> {
        let text = unsafe { self.get_composition_string(GCS_COMPSTR) }?;
        let attrs = unsafe { self.get_composition_data(GCS_COMPATTR) }.unwrap_or_default();

        let (first, last) = resolve_composition_cursor(&text, &attrs, || unsafe {
            self.get_composition_cursor(&text)
        });

        Some((text, first, last))
    }

    pub unsafe fn get_composed_text(&self) -> Option<String> {
        unsafe { self.get_composition_string(GCS_RESULTSTR) }
    }

    unsafe fn get_composition_cursor(&self, text: &str) -> Option<usize> {
        let cursor = unsafe { ImmGetCompositionStringW(self.himc, GCS_CURSORPOS, null_mut(), 0) };
        cursor_utf16_to_utf8_byte(text, cursor)
    }

    unsafe fn get_composition_string(&self, gcs_mode: u32) -> Option<String> {
        let data = unsafe { self.get_composition_data(gcs_mode) }?;
        let (prefix, shorts, suffix) = unsafe { data.align_to::<u16>() };
        if prefix.is_empty() && suffix.is_empty() {
            OsString::from_wide(shorts).into_string().ok()
        } else {
            None
        }
    }

    unsafe fn get_composition_data(&self, gcs_mode: u32) -> Option<Vec<u8>> {
        let size = match unsafe { ImmGetCompositionStringW(self.himc, gcs_mode, null_mut(), 0) } {
            0 => return Some(Vec::new()),
            size if size < 0 => return None,
            size => size,
        };

        let mut buf = Vec::<u8>::with_capacity(size as _);
        let size = unsafe {
            ImmGetCompositionStringW(
                self.himc,
                gcs_mode,
                buf.as_mut_ptr() as *mut c_void,
                size as _,
            )
        };

        if size < 0 {
            None
        } else {
            unsafe { buf.set_len(size as _) };
            Some(buf)
        }
    }

    pub unsafe fn set_ime_cursor_area(&self, spot: Position, size: Size, scale_factor: f64) {
        if !unsafe { ImeContext::system_has_ime() } {
            return;
        }

        let (x, y) = spot.to_physical::<i32>(scale_factor).into();
        let (width, height): (i32, i32) = size.to_physical::<i32>(scale_factor).into();
        let rc_area = RECT { left: x, top: y, right: x + width, bottom: y + height };
        let candidate_form = CANDIDATEFORM {
            dwIndex: 0,
            dwStyle: CFS_EXCLUDE,
            ptCurrentPos: POINT { x, y },
            rcArea: rc_area,
        };
        let composition_form = COMPOSITIONFORM {
            dwStyle: CFS_POINT,
            ptCurrentPos: POINT { x, y: y + height },
            rcArea: rc_area,
        };

        unsafe {
            ImmSetCompositionWindow(self.himc, &composition_form);
            ImmSetCandidateWindow(self.himc, &candidate_form);
        }
    }

    pub unsafe fn set_ime_allowed(hwnd: HWND, allowed: bool) {
        if !unsafe { ImeContext::system_has_ime() } {
            return;
        }

        if allowed {
            unsafe { ImmAssociateContextEx(hwnd, 0, IACE_DEFAULT) };
        } else {
            unsafe { ImmAssociateContextEx(hwnd, 0, IACE_CHILDREN) };
        }
    }

    unsafe fn system_has_ime() -> bool {
        unsafe { GetSystemMetrics(SM_IMMENABLED) != 0 }
    }
}

impl Drop for ImeContext {
    fn drop(&mut self) {
        unsafe { ImmReleaseContext(self.hwnd, self.himc) };
    }
}

/// `WM_IME_COMPOSITION` `lParam` flags that signal a preedit text, caret, attribute, or clause
/// update.
pub(crate) const WM_IME_COMPOSITION_PREEDIT_FLAGS: u32 =
    GCS_COMPSTR | GCS_CURSORPOS | GCS_COMPATTR | GCS_COMPCLAUSE;

/// Returns whether `WM_IME_COMPOSITION`'s `lparam` carries a preedit text, caret, attribute, or
/// clause update (`GCS_COMPSTR | GCS_CURSORPOS | GCS_COMPATTR | GCS_COMPCLAUSE`).
pub(crate) const fn has_preedit_update_flags(lparam: isize) -> bool {
    (lparam as u32 & WM_IME_COMPOSITION_PREEDIT_FLAGS) != 0
}

/// Returns whether a queried composition string should emit `Ime::Preedit`.
///
/// Emits whenever `text` is non-empty (covering `GCS_COMPSTR` as well as
/// `GCS_CURSORPOS`/`GCS_COMPATTR`/`GCS_COMPCLAUSE`-only updates on an active preedit). When `text`
/// is empty, only emits an explicit `GCS_COMPSTR` clear that did not already commit via
/// `GCS_RESULTSTR` in the same message, preventing post-commit cursor/attribute notifications from
/// emitting a stray empty preedit or leaving `ime_state` in `ImeState::Preedit`.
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

/// Converts the raw `LONG` returned by `ImmGetCompositionStringW(himc, GCS_CURSORPOS, ...)`
/// (UTF-16 code units, or a negative `IMM_ERROR_*` code) into a UTF-8 byte offset in `text`.
pub(crate) fn cursor_utf16_to_utf8_byte(text: &str, cursor_utf16: i32) -> Option<usize> {
    (cursor_utf16 >= 0).then(|| utf16_offset_to_utf8_byte(text, cursor_utf16 as usize))
}

/// Resolves `(first, last)` UTF-8 byte offsets for a composition string from `GCS_COMPATTR`
/// attribute bytes (indexed by UTF-16 code unit), falling back to `get_cursor` (lazy
/// `GCS_CURSORPOS` query) when no target clause attribute is present.
pub(crate) fn resolve_composition_cursor(
    text: &str,
    attrs: &[u8],
    get_cursor: impl FnOnce() -> Option<usize>,
) -> (Option<usize>, Option<usize>) {
    let mut first = None;
    let mut last = None;
    let mut boundary_before_char = 0;
    let mut attr_idx = 0;

    for chr in text.chars() {
        let Some(attr) = attrs.get(attr_idx).copied() else {
            break;
        };

        let char_is_targeted =
            attr as u32 == ATTR_TARGET_CONVERTED || attr as u32 == ATTR_TARGET_NOTCONVERTED;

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
        // IME haven't split words and select any clause yet, so trying to retrieve normal
        // cursor.
        let cursor = get_cursor();
        first = cursor;
        last = cursor;
    }

    (first, last)
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::UI::Input::Ime::{ATTR_CONVERTED, ATTR_INPUT};

    use super::*;

    #[test]
    fn utf16_cursor_converts_ascii_cjk_surrogate_pairs_and_clamps_oob() {
        // Empty string
        assert_eq!(utf16_offset_to_utf8_byte("", 0), 0);
        assert_eq!(utf16_offset_to_utf8_byte("", 5), 0);
        assert_eq!(cursor_utf16_to_utf8_byte("", 0), Some(0));
        assert_eq!(cursor_utf16_to_utf8_byte("", -1), None);

        // Pure ASCII & BMP CJK
        assert_eq!(utf16_offset_to_utf8_byte("日本語", 0), 0);
        assert_eq!(utf16_offset_to_utf8_byte("日本語", 1), 3);
        assert_eq!(utf16_offset_to_utf8_byte("日本語", 2), 6);
        assert_eq!(utf16_offset_to_utf8_byte("日本語", 3), 9);
        assert_eq!(utf16_offset_to_utf8_byte("日本語", 99), 9);

        // Mixed ASCII + emoji (U+1F600) + BMP CJK + CJK Extension B (U+20000) + emoji + ASCII
        // UTF-8 byte starts:  'a'@0(1), '😀'@1(4), '漢'@5(3), '𠀀'@8(4), '🎉'@12(4), 'b'@16(1), end=17
        // UTF-16 unit starts: 'a'@0(1), '😀'@1(2), '漢'@3(1), '𠀀'@4(2), '🎉'@6(2), 'b'@8(1), end=9
        let mixed = "a😀漢𠀀🎉b";
        let expected = [0, 1, 1, 5, 8, 8, 12, 12, 16, 17, 17];
        for (u16_off, &want_byte) in expected.iter().enumerate() {
            let got = utf16_offset_to_utf8_byte(mixed, u16_off);
            assert_eq!(got, want_byte, "utf16 offset {u16_off}");
            assert!(mixed.is_char_boundary(got), "byte {got} must be a UTF-8 char boundary");
        }
        assert_eq!(utf16_offset_to_utf8_byte(mixed, usize::MAX), mixed.len());
        assert_eq!(cursor_utf16_to_utf8_byte(mixed, 3), Some(5));
        assert_eq!(cursor_utf16_to_utf8_byte(mixed, 6), Some(12));
        assert_eq!(cursor_utf16_to_utf8_byte(mixed, i32::MAX), Some(mixed.len()));
        assert_eq!(cursor_utf16_to_utf8_byte(mixed, -1), None);
        assert_eq!(cursor_utf16_to_utf8_byte(mixed, -2), None);
        assert_eq!(cursor_utf16_to_utf8_byte(mixed, i32::MIN), None);
    }

    #[test]
    fn preedit_update_flags_and_emit_guard_handle_cursor_attr_clause_and_commit() {
        assert!(!has_preedit_update_flags(0));
        assert!(!has_preedit_update_flags(GCS_RESULTSTR as isize));

        for flag in [GCS_COMPSTR, GCS_CURSORPOS, GCS_COMPATTR, GCS_COMPCLAUSE] {
            let lparam = flag as isize;
            assert!(has_preedit_update_flags(lparam), "flag {flag:#x}");
            assert!(should_emit_preedit(lparam, false, false), "non-empty flag {flag:#x}");
            assert!(should_emit_preedit(lparam, true, false), "partial-commit flag {flag:#x}");
        }

        // Empty composition string: only an explicit uncommitted GCS_COMPSTR clear emits.
        assert!(should_emit_preedit(GCS_COMPSTR as isize, false, true));
        assert!(!should_emit_preedit(GCS_COMPSTR as isize, true, true));
        assert!(!should_emit_preedit(GCS_CURSORPOS as isize, false, true));
        assert!(!should_emit_preedit(GCS_COMPATTR as isize, false, true));
        assert!(!should_emit_preedit(GCS_COMPCLAUSE as isize, false, true));
        assert!(!should_emit_preedit((GCS_RESULTSTR | GCS_CURSORPOS) as isize, true, true));
        assert!(!should_emit_preedit((GCS_RESULTSTR | GCS_COMPATTR) as isize, true, true));
    }

    #[test]
    fn resolve_composition_cursor_tracks_target_clauses_and_utf16_caret() {
        let mixed = "a😀漢字🎉b";
        let input = ATTR_INPUT as u8;
        let conv = ATTR_CONVERTED as u8;
        let target = ATTR_TARGET_CONVERTED as u8;
        let target_unconv = ATTR_TARGET_NOTCONVERTED as u8;

        // No target clause: uses lazy GCS_CURSORPOS with UTF-16 -> UTF-8 conversion.
        let all_input = [input; 8];
        assert_eq!(
            resolve_composition_cursor(mixed, &all_input, || cursor_utf16_to_utf8_byte(mixed, 3)),
            (Some(5), Some(5)),
        );
        assert_eq!(
            resolve_composition_cursor(mixed, &[], || cursor_utf16_to_utf8_byte(mixed, 7)),
            (Some(15), Some(15)),
        );

        // Target clause on "漢字" (UTF-16 units 3..5 -> UTF-8 bytes 5..11); cursor callback unused.
        let target_middle = [conv, conv, conv, target, target, conv, conv, conv];
        assert_eq!(
            resolve_composition_cursor(mixed, &target_middle, || {
                panic!("GCS_CURSORPOS should not be queried when target clause attr is present")
            }),
            (Some(5), Some(11)),
        );

        // Target clause shifts to trailing "🎉b" (UTF-16 units 5..8 -> UTF-8 bytes 11..16).
        let target_tail = [conv, conv, conv, conv, conv, target_unconv, target_unconv, target_unconv];
        assert_eq!(
            resolve_composition_cursor(mixed, &target_tail, || {
                panic!("GCS_CURSORPOS should not be queried when target clause attr is present")
            }),
            (Some(11), Some(16)),
        );
    }
}
