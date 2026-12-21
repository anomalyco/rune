//! Accessible table, grid and treegrid counts, indices and cell spans (`El::row_count`..`El::column_span`).

use super::*;

impl El {
    /// Total number of rows in a `table`, `grid` or `treegrid` (ARIA `aria-rowcount`), when
    /// not all rows are mounted. Overrides the count a `virtual_rows` container derives from its
    /// rows.
    pub fn row_count(mut self, count: usize) -> Self {
        let count = u32::try_from(count).unwrap_or(u32::MAX);
        if self.cold.a11y.row_count() != Some(count) {
            self.cold_mut().a11y.set_row_count(count);
        }
        self
    }
    /// Total number of columns in a `table`, `grid` or `treegrid` (ARIA `aria-colcount`), when
    /// not all columns are mounted.
    pub fn column_count(mut self, count: usize) -> Self {
        let count = u32::try_from(count).unwrap_or(u32::MAX);
        if self.cold.a11y.column_count() != Some(count) {
            self.cold_mut().a11y.set_column_count(count);
        }
        self
    }
    /// This element's 1-based row index in a `table`, `grid` or `treegrid` (ARIA
    /// `aria-rowindex`), on a `row`, `cell`, `gridcell`, `columnheader` or `rowheader`.
    /// Rows directly under a `virtual_rows` `table` or `grid` get it without this.
    pub fn row_index(mut self, index: usize) -> Self {
        let index = u32::try_from(index).unwrap_or(u32::MAX);
        if self.cold.a11y.row_index() != Some(index) {
            self.cold_mut().a11y.set_row_index(index);
        }
        self
    }
    /// This element's 1-based column index in a `table`, `grid` or `treegrid` (ARIA
    /// `aria-colindex`), on a `row`, `cell`, `gridcell`, `columnheader` or `rowheader`.
    pub fn column_index(mut self, index: usize) -> Self {
        let index = u32::try_from(index).unwrap_or(u32::MAX);
        if self.cold.a11y.column_index() != Some(index) {
            self.cold_mut().a11y.set_column_index(index);
        }
        self
    }
    /// How many rows this merged `cell`, `gridcell`, `columnheader` or `rowheader` covers
    /// (ARIA `aria-rowspan`; 1 unless set): VoiceOver, Narrator and Orca read it with the cell's
    /// place (macOS `AXRowIndexRange`, UIA `GridItem.RowSpan`, AT-SPI `TableCell.RowSpan`).
    /// A cell laid out over several rows says so here.
    pub fn row_span(mut self, rows: usize) -> Self {
        let span = std::num::NonZeroU32::new(rows.clamp(1, u32::MAX as usize) as u32);
        if self.cold.a11y.row_span() != span {
            self.cold_mut().a11y.set_row_span(span);
        }
        self
    }
    /// How many columns this merged `cell`, `gridcell`, `columnheader` or `rowheader` covers
    /// (ARIA `aria-colspan`; 1 unless set), as [`El::row_span`] for rows.
    pub fn column_span(mut self, columns: usize) -> Self {
        let span = std::num::NonZeroU32::new(columns.clamp(1, u32::MAX as usize) as u32);
        if self.cold.a11y.column_span() != span {
            self.cold_mut().a11y.set_column_span(span);
        }
        self
    }
}
