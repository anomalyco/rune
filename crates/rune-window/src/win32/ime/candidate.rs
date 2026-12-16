//! Per-window IMM32 candidate list placement tracking across all 4 Win32 indices (`0..4`).

use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::UI::Input::Ime::{
    CANDIDATEFORM, CFS_EXCLUDE, CFS_POINT, COMPOSITIONFORM, IMN_CHANGECANDIDATE,
    IMN_CLOSECANDIDATE, IMN_OPENCANDIDATE,
};

use crate::dpi::{Position, Size};

/// Win32 IMM32 supports up to four candidate list windows (`dwIndex` `0..=3`).
pub(crate) const MAX_CANDIDATE_LISTS: u32 = 4;

/// Bitmask covering valid Win32 candidate list indices `0..4`.
pub(crate) const CANDIDATE_LIST_MASK: u32 = (1u32 << MAX_CANDIDATE_LISTS) - 1;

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
            }
            IMN_CLOSECANDIDATE => {
                self.open_mask &= !bits;
                None
            }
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

/// Converts a cursor `(spot, size)` and `scale_factor` into a physical client-coordinate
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
/// anchored at the bottom-left edge of `rc_area` (`(left, bottom)`).
pub(crate) const fn build_candidate_form(dw_index: u32, rc_area: RECT) -> CANDIDATEFORM {
    CANDIDATEFORM {
        dwIndex: dw_index,
        dwStyle: CFS_EXCLUDE,
        ptCurrentPos: POINT { x: rc_area.left, y: rc_area.bottom },
        rcArea: rc_area,
    }
}

/// Builds a Win32 `COMPOSITIONFORM` with `CFS_POINT` anchored at `(rc_area.left, rc_area.bottom)`.
pub(crate) const fn build_composition_form(rc_area: RECT) -> COMPOSITIONFORM {
    COMPOSITIONFORM {
        dwStyle: CFS_POINT,
        ptCurrentPos: POINT { x: rc_area.left, y: rc_area.bottom },
        rcArea: rc_area,
    }
}