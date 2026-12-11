//! Full-width row mapping (`O(log S)` in section count `S`) for sectioned 2D virtual grids
//! ([`crate::El::virtual_grid_full_rows`] / [`crate::El::virtual_grid_sections`]).

use std::ops::Range;

use super::RowExtentIndex;

/// One full-width row entry inside a 2D wrapped virtual grid.
#[derive(Clone, Copy, Debug)]
pub(crate) struct GridFullRow {
    /// 0-based item index in the virtual grid's flat sequence.
    pub(crate) item: usize,
    /// Optional initial estimated height in logical points (`None` uses the grid's cell height).
    pub(crate) height: Option<f32>,
}

impl GridFullRow {
    /// Clamps a user-supplied full-row height estimate to a finite value `>= 1.0`.
    #[inline]
    pub(crate) fn sanitize_height(height: Option<f32>) -> Option<f32> {
        height.map(|h| if h.is_finite() { h.max(1.0) } else { 1.0 })
    }
}

impl PartialEq for GridFullRow {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.item == other.item
            && self.height.map(f32::to_bits) == other.height.map(f32::to_bits)
    }
}

impl Eq for GridFullRow {}

#[derive(Clone, Copy, Debug, PartialEq)]
struct BreakEntry {
    item: usize,
    row: usize,
    height: Option<f32>,
}

/// Compact prefix table mapping flat item indices `0..len` to 2D grid rows `0..total_rows` when
/// full-width rows (section headers/dividers) break tile runs before starting their own row.
///
/// Empty (zero allocations) for flat grids without full-width rows and for 1D virtual lists.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct GridRowMap {
    breaks: Vec<BreakEntry>,
    total_rows: usize,
}

impl GridRowMap {
    /// Builds the `O(S)` row table for `len` items wrapped at `cols` columns with sorted,
    /// deduplicated `full_rows`. Returns an empty map when `cols == 0`, `len == 0`, or no
    /// full-row index falls within `0..len`.
    pub(crate) fn build(len: usize, cols: usize, full_rows: Option<&[GridFullRow]>) -> Self {
        if cols == 0 || len == 0 {
            return Self::default();
        }
        let Some(fr) = full_rows.filter(|s| !s.is_empty()) else {
            return Self::default();
        };
        let mut breaks = Vec::new();
        let mut cur_item = 0usize;
        let mut cur_row = 0usize;
        for &entry in fr {
            if entry.item >= len {
                break;
            }
            if entry.item < cur_item {
                continue;
            }
            let tiles_before = entry.item - cur_item;
            cur_row += tiles_before.div_ceil(cols);
            breaks.push(BreakEntry {
                item: entry.item,
                row: cur_row,
                height: entry.height,
            });
            cur_row += 1;
            cur_item = entry.item + 1;
        }
        if breaks.is_empty() {
            return Self::default();
        }
        let trailing_tiles = len.saturating_sub(cur_item);
        let total_rows = cur_row + trailing_tiles.div_ceil(cols);
        Self { breaks, total_rows }
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.breaks.clear();
        self.total_rows = 0;
    }

    #[inline]
    pub(crate) fn is_active(&self) -> bool {
        !self.breaks.is_empty()
    }

    #[inline]
    pub(crate) fn estimated_bytes(&self) -> usize {
        self.breaks.capacity().saturating_mul(std::mem::size_of::<BreakEntry>())
    }

    #[inline]
    pub(crate) fn row_count(&self, len: usize, cols: usize) -> usize {
        if self.is_active() {
            self.total_rows
        } else if cols > 0 {
            len.div_ceil(cols)
        } else {
            len
        }
    }

    /// 0-based grid row index containing item `item`, in `O(log S)`.
    #[inline]
    pub(crate) fn row_of_item(&self, item: usize, cols: usize) -> usize {
        if !self.is_active() {
            return item.checked_div(cols).unwrap_or(item);
        }
        let pos = self.breaks.partition_point(|b| b.item < item);
        if let Some(b) = self.breaks.get(pos)
            && b.item == item
        {
            return b.row;
        }
        let (run_start_item, run_start_row) = if pos == 0 {
            (0, 0)
        } else {
            let prev = self.breaks[pos - 1];
            (prev.item + 1, prev.row + 1)
        };
        run_start_row + (item - run_start_item) / cols.max(1)
    }

    /// Item index range lying on grid row `row`, in `O(log S)`. Returns `len..len` when
    /// `row >= row_count`.
    #[inline]
    pub(crate) fn row_item_range(&self, row: usize, len: usize, cols: usize) -> Range<usize> {
        if len == 0 {
            return 0..0;
        }
        if !self.is_active() {
            return if cols > 0 {
                let lo = row.saturating_mul(cols).min(len);
                lo..(lo + cols).min(len)
            } else {
                let r = row.min(len);
                r..(r + 1).min(len)
            };
        }
        if row >= self.total_rows {
            return len..len;
        }
        let pos = self.breaks.partition_point(|b| b.row < row);
        if let Some(b) = self.breaks.get(pos)
            && b.row == row
        {
            return b.item..(b.item + 1).min(len);
        }
        let (run_start_item, run_start_row) = if pos == 0 {
            (0, 0)
        } else {
            let prev = self.breaks[pos - 1];
            (prev.item + 1, prev.row + 1)
        };
        let run_end_item = self.breaks.get(pos).map_or(len, |b| b.item);
        let c = cols.max(1);
        let lo = (run_start_item + (row - run_start_row).saturating_mul(c)).min(run_end_item);
        let hi = (lo + c).min(run_end_item);
        lo..hi
    }

    /// Whether flat item `item` is a full-width grid row (`O(log S)`).
    #[inline]
    pub(crate) fn is_full_row_item(&self, item: usize) -> bool {
        self.is_active() && self.breaks.binary_search_by_key(&item, |b| b.item).is_ok()
    }

    /// Item index of the first full-width row strictly after `item` (`O(log S)`).
    #[inline]
    pub(crate) fn next_full_row_after(&self, item: usize) -> Option<usize> {
        if !self.is_active() {
            return None;
        }
        let pos = self.breaks.partition_point(|b| b.item <= item);
        self.breaks.get(pos).map(|b| b.item)
    }

    /// Initial estimated height configured for full-width row `row`, if any (`O(log S)`).
    #[inline]
    pub(crate) fn full_row_height(&self, row: usize) -> Option<f32> {
        if !self.is_active() {
            return None;
        }
        let idx = self.breaks.binary_search_by_key(&row, |b| b.row).ok()?;
        self.breaks[idx].height
    }

    /// Seeds explicit full-row height estimates into a freshly initialized [`RowExtentIndex`]
    /// in `O(S log R)`.
    pub(crate) fn apply_heights(&self, extents: &mut RowExtentIndex) {
        for b in &self.breaks {
            if let Some(h) = b.height {
                extents.set_extent(b.row, f64::from(h));
            }
        }
    }
}
