#![forbid(unsafe_code)]
//! Committed tree-wide layout scan bits and per-solve metadata extracted from
//! [`crate::runtime::node_index::NodeIndex`].

use super::NodeId;

/// Committed tree-wide layout scan bits cached alongside a synchronized node index.
#[doc(hidden)] pub const SCAN_VALID: u8 = 1 << 0;
#[doc(hidden)] pub const SCAN_ASPECT_FIT: u8 = 1 << 1;
#[doc(hidden)] pub const SCAN_TRAILING: u8 = 1 << 2;
#[doc(hidden)] pub const SCAN_AUTO_LINE_WIDGETS: u8 = 1 << 3;
#[doc(hidden)] pub const SCAN_SECURE: u8 = 1 << 4;

/// Committed and staged `SCAN_*` presence bits for the retained tree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct ScanFlags {
    /// Committed `SCAN_*` bits for `TreeState::nodes`, valid when `SCAN_VALID` is set.
    committed: u8,
    /// Staged `SCAN_*` bits from the latest `solve_inner`, promoted on sync.
    pending: u8,
}

impl ScanFlags {
    #[inline(always)]
    #[doc(hidden)]
    pub const fn committed_raw(self) -> u8 {
        self.committed
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn restore_committed(&mut self, flags: u8) {
        self.committed = flags;
    }

    #[inline(always)]
    #[doc(hidden)]
    pub const fn committed_if_valid(self) -> Option<u8> {
        if (self.committed & SCAN_VALID) != 0 {
            Some(self.committed)
        } else {
            None
        }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn set_pending(&mut self, flags: u8) {
        self.pending = flags | SCAN_VALID;
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn clear_pending(&mut self) {
        self.pending = 0;
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn clear_committed(&mut self) {
        self.committed = 0;
    }

    /// Promotes staged `pending` flags into `committed` when `synced` is `true` and `SCAN_VALID`
    /// is set; clears `committed` otherwise. Always clears `pending`.
    #[inline(always)]
    #[doc(hidden)]
    pub fn promote_pending(&mut self, synced: bool) {
        self.committed = if synced && (self.pending & SCAN_VALID) != 0 {
            self.pending
        } else {
            0
        };
        self.pending = 0;
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn mark_committed_secure(&mut self) {
        if (self.committed & SCAN_VALID) != 0 {
            self.committed |= SCAN_SECURE;
        }
    }
}

/// Per-solve Taffy visit count, reused-epoch flag, and single-virtual-grid identity token.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct SolveMeta {
    /// Taffy node visits recorded by the latest `solve_inner` (`None` before solve or after clear).
    last_taffy_visits: Option<usize>,
    /// Whether the latest `solve_inner` bumped `epoch` on any node inside a `ReusedSpan`.
    last_bumped_reused_epoch: bool,
    /// Single virtual grid container whose window stayed `w.same` with non-empty keys and `shown`
    /// on this pass (cleared on multiple grids so multi-grid trees fall back conservatively).
    same_grid_id: Option<NodeId>,
    same_grid_multi: bool,
}

impl SolveMeta {
    #[inline(always)]
    #[doc(hidden)]
    pub fn set_last_solve(&mut self, taffy_visits: usize, bumped_reused_epoch: bool) {
        self.last_taffy_visits = Some(taffy_visits);
        self.last_bumped_reused_epoch = bumped_reused_epoch;
    }

    #[inline(always)]
    #[doc(hidden)]
    pub const fn last_taffy_visits(&self) -> Option<usize> {
        self.last_taffy_visits
    }

    #[inline(always)]
    #[doc(hidden)]
    pub const fn last_bumped_reused_epoch(&self) -> bool {
        self.last_bumped_reused_epoch
    }

    /// Invalidates per-solve Taffy visit and virtual-grid identity tokens so post-commit solves
    /// (such as `live_size`) never reuse a prior commit's `measure_grid_children` skip.
    #[inline(always)]
    #[doc(hidden)]
    pub fn clear(&mut self) {
        self.last_taffy_visits = None;
        self.same_grid_id = None;
        self.same_grid_multi = false;
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn clear_same_grid(&mut self) {
        self.same_grid_id = None;
        self.same_grid_multi = false;
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn record_same_grid(&mut self, id: Option<NodeId>) {
        if self.same_grid_multi {
            return;
        }
        match (self.same_grid_id, id) {
            (None, Some(gid)) => self.same_grid_id = Some(gid),
            _ => {
                self.same_grid_id = None;
                self.same_grid_multi = true;
            }
        }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn is_same_grid(&self, id: NodeId) -> bool {
        !self.same_grid_multi && self.same_grid_id == Some(id)
    }
}
