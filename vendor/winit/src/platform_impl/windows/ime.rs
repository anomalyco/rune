use std::cell::RefCell;
use std::collections::HashMap;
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
    IMN_CHANGECANDIDATE, IMN_CLOSECANDIDATE, IMN_OPENCANDIDATE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_IMMENABLED};

use crate::dpi::{Position, Size};
use crate::platform::windows::HWND;

/// Win32 IMM32 supports up to four candidate list windows (`dwIndex` `0..=3`).
pub(crate) const MAX_CANDIDATE_LISTS: u32 = 4;
/// Bitmask covering valid Win32 candidate list indices `0..4`.
pub(crate) const CANDIDATE_LIST_MASK: u32 = (1u32 << MAX_CANDIDATE_LISTS) - 1;

thread_local! {
    static CANDIDATE_STATES: RefCell<HashMap<HWND, CandidateWindowState>> =
        RefCell::new(HashMap::new());
}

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

        let mask = if self.hwnd != 0 {
            CANDIDATE_STATES.with(|states| {
                states.borrow_mut().entry(self.hwnd).or_default().set_cursor_area(spot, size)
            })
        } else {
            1
        };

        if self.himc == 0 {
            return;
        }

        let rc_area = candidate_area_rect(spot, size, scale_factor);
        let composition_form = build_composition_form(rc_area);

        unsafe {
            ImmSetCompositionWindow(self.himc, &composition_form);
            for dw_index in candidate_indices(mask) {
                let candidate_form = build_candidate_form(dw_index, rc_area);
                ImmSetCandidateWindow(self.himc, &candidate_form);
            }
        }
    }

    /// Updates open candidate list indices from `WM_IME_NOTIFY` (`IMN_OPENCANDIDATE`,
    /// `IMN_CHANGECANDIDATE`, `IMN_CLOSECANDIDATE`) and immediately re-applies `CANDIDATEFORM`
    /// placement for all open indices (plus `0`) when a candidate list opens or updates.
    pub unsafe fn handle_ime_notify(
        hwnd: HWND,
        command: u32,
        lparam: isize,
        scale_factor: f64,
    ) {
        if hwnd == 0 {
            return;
        }

        let refresh = CANDIDATE_STATES.with(|states| {
            let mut states = states.borrow_mut();
            let entry = states.entry(hwnd).or_default();
            entry.on_ime_notify(command, lparam)
        });

        let Some(((spot, size), mask)) = refresh else {
            return;
        };

        if !unsafe { ImeContext::system_has_ime() } {
            return;
        }

        let ime_context = unsafe { ImeContext::current(hwnd) };
        if ime_context.himc == 0 {
            return;
        }

        let rc_area = candidate_area_rect(spot, size, scale_factor);
        for dw_index in candidate_indices(mask) {
            let candidate_form = build_candidate_form(dw_index, rc_area);
            unsafe { ImmSetCandidateWindow(ime_context.himc, &candidate_form) };
        }
    }

    pub(crate) fn on_end_composition(hwnd: HWND) {
        if hwnd == 0 {
            return;
        }
        CANDIDATE_STATES.with(|states| {
            if let Some(state) = states.borrow_mut().get_mut(&hwnd) {
                state.on_end_composition();
            }
        });
    }

    pub(crate) fn remove_window_state(hwnd: HWND) {
        if hwnd == 0 {
            return;
        }
        CANDIDATE_STATES.with(|states| {
            states.borrow_mut().remove(&hwnd);
        });
    }

    pub unsafe fn set_ime_allowed(hwnd: HWND, allowed: bool) {
        if !allowed && hwnd != 0 {
            CANDIDATE_STATES.with(|states| {
                if let Some(state) = states.borrow_mut().get_mut(&hwnd) {
                    state.on_ime_allowed(false);
                }
            });
        }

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
        if self.himc != 0 {
            unsafe { ImmReleaseContext(self.hwnd, self.himc) };
        }
    }
}

/// Per-window candidate list placement state tracked across `set_ime_cursor_area` and
/// `WM_IME_NOTIFY` (`IMN_OPENCANDIDATE` / `IMN_CHANGECANDIDATE` / `IMN_CLOSECANDIDATE`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct CandidateWindowState {
    cursor_area: Option<(Position, Size)>,
    open_mask: u32,
}

impl CandidateWindowState {
    /// Records the latest logical/physical cursor area and returns the candidate index bitmask
    /// to update (always includes `dwIndex: 0` plus any currently open indices in `1..4`).
    pub(crate) fn set_cursor_area(&mut self, spot: Position, size: Size) -> u32 {
        self.cursor_area = Some((spot, size));
        (self.open_mask | 1) & CANDIDATE_LIST_MASK
    }

    /// Processes a `WM_IME_NOTIFY` command (`wParam`) and candidate bitmask (`lParam`).
    /// Returns the stored `(spot, size)` and target candidate index bitmask when candidate
    /// placement must be refreshed immediately.
    pub(crate) fn on_ime_notify(
        &mut self,
        command: u32,
        lparam: isize,
    ) -> Option<((Position, Size), u32)> {
        let bits = (lparam as u32) & CANDIDATE_LIST_MASK;
        match command {
            IMN_OPENCANDIDATE | IMN_CHANGECANDIDATE => {
                self.open_mask |= bits;
                let target_mask = (self.open_mask | bits | 1) & CANDIDATE_LIST_MASK;
                self.cursor_area.map(|area| (area, target_mask))
            },
            IMN_CLOSECANDIDATE => {
                self.open_mask &= !bits;
                None
            },
            _ => None,
        }
    }

    /// Clears tracked open candidate lists when composition ends, retaining the last cursor area
    /// for a subsequent composition in the same field.
    pub(crate) fn on_end_composition(&mut self) {
        self.open_mask = 0;
    }

    /// Clears tracked candidate lists and cached cursor area when IME is disallowed on the window.
    pub(crate) fn on_ime_allowed(&mut self, allowed: bool) {
        if !allowed {
            self.open_mask = 0;
            self.cursor_area = None;
        }
    }

    #[cfg(test)]
    pub(crate) const fn open_mask(&self) -> u32 {
        self.open_mask
    }
}

/// Yields valid Win32 IMM32 candidate list indices (`0..4`) set in `mask`.
pub(crate) fn candidate_indices(mask: u32) -> impl Iterator<Item = u32> {
    (0..MAX_CANDIDATE_LISTS).filter(move |&idx| (mask & (1u32 << idx)) != 0)
}

/// Converts a winit cursor `(spot, size)` and `scale_factor` into a physical client-coordinate
/// exclusion rectangle, clamping non-positive dimensions to `0` and saturating `i32` bounds.
pub(crate) fn candidate_area_rect(spot: Position, size: Size, scale_factor: f64) -> RECT {
    let scale = if scale_factor.is_finite() && scale_factor > 0.0 { scale_factor } else { 1.0 };
    let (x, y): (i32, i32) = spot.to_physical::<i32>(scale).into();
    let (raw_w, raw_h): (i32, i32) = size.to_physical::<i32>(scale).into();
    let width = raw_w.max(0);
    let height = raw_h.max(0);
    RECT { left: x, top: y, right: x.saturating_add(width), bottom: y.saturating_add(height) }
}

/// Builds a Win32 `CANDIDATEFORM` for `dw_index` using `CFS_EXCLUDE` with `ptCurrentPos`
/// anchored at the bottom-left edge of `rc_area` (`(left, bottom)`) and `rcArea` excluding the
/// active preedit/caret line.
pub(crate) const fn build_candidate_form(dw_index: u32, rc_area: RECT) -> CANDIDATEFORM {
    CANDIDATEFORM {
        dwIndex: dw_index,
        dwStyle: CFS_EXCLUDE,
        ptCurrentPos: POINT { x: rc_area.left, y: rc_area.bottom },
        rcArea: rc_area,
    }
}

/// Builds a Win32 `COMPOSITIONFORM` with `CFS_POINT` anchored at the bottom-left edge of `rc_area`.
pub(crate) const fn build_composition_form(rc_area: RECT) -> COMPOSITIONFORM {
    COMPOSITIONFORM {
        dwStyle: CFS_POINT,
        ptCurrentPos: POINT { x: rc_area.left, y: rc_area.bottom },
        rcArea: rc_area,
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
    use windows_sys::Win32::UI::Input::Ime::{
        ATTR_CONVERTED, ATTR_INPUT, IMN_SETCANDIDATEPOS, IMN_SETOPENSTATUS,
    };

    use crate::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize};

    use super::*;

    #[test]
    fn candidate_form_uses_bottom_edge_anchor_and_cfs_exclude_rect() {
        let spot = Position::Logical(LogicalPosition::new(40.0, 50.0));
        let size = Size::Logical(LogicalSize::new(36.0, 18.0));

        // 1.0x DPI
        let rect_1x = candidate_area_rect(spot, size, 1.0);
        assert_eq!((rect_1x.left, rect_1x.top, rect_1x.right, rect_1x.bottom), (40, 50, 76, 68));
        let cf0 = build_candidate_form(0, rect_1x);
        let comp = build_composition_form(rect_1x);
        assert_eq!(cf0.dwIndex, 0);
        assert_eq!(cf0.dwStyle, CFS_EXCLUDE);
        assert_eq!((cf0.ptCurrentPos.x, cf0.ptCurrentPos.y), (40, 68));
        assert_eq!((cf0.ptCurrentPos.x, cf0.ptCurrentPos.y), (comp.ptCurrentPos.x, comp.ptCurrentPos.y));
        assert_eq!(
            (cf0.rcArea.left, cf0.rcArea.top, cf0.rcArea.right, cf0.rcArea.bottom),
            (40, 50, 76, 68),
        );

        // 1.5x DPI
        let rect_15x = candidate_area_rect(spot, size, 1.5);
        assert_eq!((rect_15x.left, rect_15x.top, rect_15x.right, rect_15x.bottom), (60, 75, 114, 102));
        let cf2 = build_candidate_form(2, rect_15x);
        assert_eq!(cf2.dwIndex, 2);
        assert_eq!(cf2.dwStyle, CFS_EXCLUDE);
        assert_eq!((cf2.ptCurrentPos.x, cf2.ptCurrentPos.y), (60, 102));

        // Negative sizes clamp to 0; non-positive scale falls back to 1.0; huge coordinates saturate.
        let neg = candidate_area_rect(
            Position::Logical(LogicalPosition::new(10.0, 20.0)),
            Size::Logical(LogicalSize::new(-5.0, -8.0)),
            0.0,
        );
        assert_eq!((neg.left, neg.top, neg.right, neg.bottom), (10, 20, 10, 20));
        let sat = candidate_area_rect(
            Position::Physical(PhysicalPosition::new(i32::MAX - 5, i32::MAX - 2)),
            Size::Physical(PhysicalSize::new(100, 100)),
            1.0,
        );
        assert_eq!((sat.left, sat.top, sat.right, sat.bottom), (i32::MAX - 5, i32::MAX - 2, i32::MAX, i32::MAX));
    }

    #[test]
    fn candidate_indices_cover_dwindex_0_through_3_and_mask_high_bits() {
        assert_eq!(candidate_indices(0).collect::<Vec<_>>(), Vec::<u32>::new());
        assert_eq!(candidate_indices(0b0001).collect::<Vec<_>>(), vec![0]);
        assert_eq!(candidate_indices(0b0010).collect::<Vec<_>>(), vec![1]);
        assert_eq!(candidate_indices(0b1010).collect::<Vec<_>>(), vec![1, 3]);
        assert_eq!(candidate_indices(0b1111).collect::<Vec<_>>(), vec![0, 1, 2, 3]);
        assert_eq!(candidate_indices(u32::MAX).collect::<Vec<_>>(), vec![0, 1, 2, 3]);

        let rect = RECT { left: 10, top: 20, right: 30, bottom: 40 };
        for idx in 0..MAX_CANDIDATE_LISTS {
            let cf = build_candidate_form(idx, rect);
            assert_eq!(cf.dwIndex, idx);
            assert_eq!(cf.dwStyle, CFS_EXCLUDE);
            assert_eq!((cf.ptCurrentPos.x, cf.ptCurrentPos.y), (10, 40));
        }
    }

    #[test]
    fn candidate_window_state_tracks_open_change_close_and_refreshes_indices() {
        let mut state = CandidateWindowState::default();
        let area1 = (
            Position::Logical(LogicalPosition::new(12.0, 24.0)),
            Size::Logical(LogicalSize::new(2.0, 16.0)),
        );
        let area2 = (
            Position::Logical(LogicalPosition::new(48.0, 24.0)),
            Size::Logical(LogicalSize::new(32.0, 16.0)),
        );

        // IMN_OPENCANDIDATE before any cursor area records open bits without refreshing yet.
        assert_eq!(state.on_ime_notify(IMN_OPENCANDIDATE, 0b0010), None);
        assert_eq!(state.open_mask(), 0b0010);

        // Subsequent set_cursor_area refreshes index 0 plus the already-open index 1.
        let mask = state.set_cursor_area(area1.0, area1.1);
        assert_eq!(candidate_indices(mask).collect::<Vec<_>>(), vec![0, 1]);

        // Opening candidate lists 2 and 3 refreshes 0, 1, 2, 3 immediately.
        let (refresh_area, refresh_mask) =
            state.on_ime_notify(IMN_OPENCANDIDATE, 0b1100).expect("refresh on open");
        assert_eq!(refresh_area, area1);
        assert_eq!(candidate_indices(refresh_mask).collect::<Vec<_>>(), vec![0, 1, 2, 3]);

        // IMN_CHANGECANDIDATE also refreshes active indices with latest cursor area.
        let mask2 = state.set_cursor_area(area2.0, area2.1);
        assert_eq!(candidate_indices(mask2).collect::<Vec<_>>(), vec![0, 1, 2, 3]);
        let (chg_area, chg_mask) =
            state.on_ime_notify(IMN_CHANGECANDIDATE, 0b0100).expect("refresh on change");
        assert_eq!(chg_area, area2);
        assert_eq!(candidate_indices(chg_mask).collect::<Vec<_>>(), vec![0, 1, 2, 3]);

        // Unrelated IMN notifications (especially IMN_SETCANDIDATEPOS) never trigger refreshes.
        assert_eq!(state.on_ime_notify(IMN_SETCANDIDATEPOS, 0b1111), None);
        assert_eq!(state.on_ime_notify(IMN_SETOPENSTATUS, 0b1111), None);

        // Closing list 1 leaves 2 and 3 open; closing all leaves only index 0 for cursor updates.
        assert_eq!(state.on_ime_notify(IMN_CLOSECANDIDATE, 0b0010), None);
        assert_eq!(state.open_mask(), 0b1100);
        let mask3 = state.set_cursor_area(area2.0, area2.1);
        assert_eq!(candidate_indices(mask3).collect::<Vec<_>>(), vec![0, 2, 3]);

        assert_eq!(state.on_ime_notify(IMN_CLOSECANDIDATE, 0b1111), None);
        assert_eq!(state.open_mask(), 0);
        let mask4 = state.set_cursor_area(area2.0, area2.1);
        assert_eq!(candidate_indices(mask4).collect::<Vec<_>>(), vec![0]);

        // IMN_OPENCANDIDATE with lparam == 0 still refreshes dwIndex 0 defensively.
        let (_, zero_mask) =
            state.on_ime_notify(IMN_OPENCANDIDATE, 0).expect("refresh index 0 on lparam == 0");
        assert_eq!(candidate_indices(zero_mask).collect::<Vec<_>>(), vec![0]);

        // End composition clears open_mask while preserving cursor_area; disallow clears both.
        state.on_ime_notify(IMN_OPENCANDIDATE, 0b1010);
        state.on_end_composition();
        assert_eq!(state.open_mask(), 0);
        assert!(state.on_ime_notify(IMN_OPENCANDIDATE, 0b0001).is_some());

        state.on_ime_allowed(false);
        assert_eq!(state.open_mask(), 0);
        assert_eq!(state.on_ime_notify(IMN_OPENCANDIDATE, 0b0001), None);
    }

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
