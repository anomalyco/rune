//! Optional frame wrapping, header-cell decoration, collapse, and column-hiding for Markdown tables.

use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use rune::{El, col};

use crate::markdown::frames::{TableFrame, TableHeaderCell};
use crate::markdown::memo::PairHasher;
use crate::markdown::parser::{SpanMap, unpadded_cow};
use crate::markdown::{Inline, Renderer, Table};

/// Active per-table metadata exposed to [`Rows::head`], `table_row`, and `WindowedTable` while
/// rendering a single Markdown table with `TableWire` attached.
pub(in crate::markdown) struct ActiveTable {
    pub(super) sub_index: usize,
    pub(super) visible_cols: Option<Box<[usize]>>,
    pub(super) open: bool,
    pub(super) total_count: usize,
    pub(super) visible_count: usize,
    pub(super) filter_hash: u64,
}

impl ActiveTable {
    #[inline]
    pub(super) fn original_col(&self, visible_idx: usize) -> usize {
        self.visible_cols
            .as_deref()
            .and_then(|cols| cols.get(visible_idx).copied())
            .unwrap_or(visible_idx)
    }
}

pub(super) struct TableRender {
    pub(super) el: El,
    pub(super) cap: Option<f32>,
    pub(super) center: bool,
    pub(super) nudge: f32,
    pub(super) unmirror: bool,
    pub(super) overflows: bool,
    pub(super) live_cols: bool,
}

impl TableRender {
    #[inline]
    pub(super) fn finish(self) -> El {
        apply_outer(self.el, self.cap, self.center, self.nudge, self.unmirror)
    }
}

#[inline]
fn apply_outer(el: El, cap: Option<f32>, center: bool, nudge: f32, unmirror: bool) -> El {
    let el = match cap {
        Some(cap) => el.max_w(cap),
        None => el,
    };
    if center { centre_nudged(el, nudge, unmirror) } else { el }
}

/// Centres `el` in its column, then moves it `nudge` points to the right (left when negative). A
/// one-sided margin of twice the nudge shifts the centred box by the nudge. When `unmirror` is
/// `true` (the table has an explicit direction already baked into `nudge`), keeps the margin
/// physical inside an RTL parent so it is not double-mirrored; neutral tables keep parent mirroring.
#[inline]
pub(super) fn centre_nudged(el: El, nudge: f32, unmirror: bool) -> El {
    let el = el.self_center_clamped();
    let el = if nudge > 0.01 {
        el.ml(2.0 * nudge)
    } else if nudge < -0.01 {
        el.mr(-2.0 * nudge)
    } else {
        return el;
    };
    if unmirror { el.unmirrored() } else { el }
}

struct ActiveGuard<'a> {
    slot: &'a RefCell<Option<Rc<ActiveTable>>>,
    prev: Option<Rc<ActiveTable>>,
}

impl Drop for ActiveGuard<'_> {
    fn drop(&mut self) {
        self.slot.replace(self.prev.take());
    }
}

fn filter_table(
    t: &Table,
    head_maps: &[SpanMap],
    row_maps: &[Vec<SpanMap>],
    visible: &[usize],
) -> (Table, Vec<SpanMap>, Vec<Vec<SpanMap>>) {
    let empty_inl = Inline::default;
    let empty_map = SpanMap::default;
    let align = visible.iter().map(|&j| t.align.get(j).copied().unwrap_or_default()).collect();
    let head = visible.iter().map(|&j| t.head.get(j).cloned().unwrap_or_else(empty_inl)).collect();
    let rows = t
        .rows
        .iter()
        .map(|row| visible.iter().map(|&j| row.get(j).cloned().unwrap_or_else(empty_inl)).collect())
        .collect();
    let f_head_maps = if head_maps.is_empty() {
        Vec::new()
    } else {
        visible.iter().map(|&j| head_maps.get(j).cloned().unwrap_or_else(empty_map)).collect()
    };
    let f_row_maps = if row_maps.is_empty() {
        Vec::new()
    } else {
        row_maps
            .iter()
            .map(|row| visible.iter().map(|&j| row.get(j).cloned().unwrap_or_else(empty_map)).collect())
            .collect()
    };
    (Table { align, head, rows, open: t.open }, f_head_maps, f_row_maps)
}

impl Renderer<'_> {
    fn table_has_highlight(&self, t: &Table, head_maps: &[SpanMap], row_maps: &[Vec<SpanMap>]) -> bool {
        if self.highlights.is_empty() {
            return false;
        }
        let hit = |inl: &Inline, map: &SpanMap| {
            self.highlights.iter().any(|(ranges, _)| !map.map_ranges(ranges, &inl.text).is_empty())
        };
        t.head.iter().zip(head_maps).any(|(c, m)| hit(c, m))
            || t.rows.iter().zip(row_maps).any(|(r, ms)| r.iter().zip(ms).any(|(c, m)| hit(c, m)))
    }

    pub(in crate::markdown) fn table(
        &self,
        t: &Table,
        pre_block: Option<&crate::markdown::memo::PreBlock>,
        head_maps: &[SpanMap],
        row_maps: &[Vec<SpanMap>],
        top_level: bool,
    ) -> El {
        let Some(wire) = self.table_wire.clone() else {
            return self.table_body(t, pre_block, head_maps, row_maps, top_level, false).finish();
        };
        let sub_index = self.block_tables.get();
        self.block_tables.set(sub_index + 1);
        let key = self.current_block_key.borrow().clone();
        let n = t.align.len().max(t.head.len()).max(1);
        let collapsed = wire.collapsed.as_ref().is_some_and(|f| f(&key, sub_index));
        let mut visible = Vec::new();
        let mut hidden = Vec::new();
        if let Some(is_hidden) = &wire.column_hidden {
            for col_idx in 0..n {
                if is_hidden(&key, sub_index, col_idx) {
                    hidden.push(col_idx);
                } else {
                    visible.push(col_idx);
                }
            }
            // Never hide every column: keep the first column visible if all were hidden.
            if visible.is_empty() && !hidden.is_empty() {
                visible.push(hidden.remove(0));
            }
        }
        let has_frame = wire.frame.is_some();
        let headers: Vec<String> = if has_frame {
            (0..n)
                .map(|j| t.head.get(j).map_or_else(String::new, |c| unpadded_cow(&c.text).into_owned()))
                .collect()
        } else {
            Vec::new()
        };
        let has_highlight = has_frame && self.table_has_highlight(t, head_maps, row_maps);
        if collapsed {
            let Some(frame_fn) = &wire.frame else {
                return col().key("collapsed").w_full().h(0.0);
            };
            let tf = TableFrame {
                key: &key,
                sub_index,
                top_level,
                open: t.open,
                row_count: t.rows.len(),
                column_count: n,
                headers: &headers,
                hidden_columns: &hidden,
                collapsed: true,
                overflows: false,
                has_highlight,
            };
            let el = frame_fn(col().key("collapsed").w_full(), &tf);
            let center = top_level && self.s.prose_center && self.s.prose_width.is_some();
            if center && let Some(pw) = self.s.prose_width {
                let cap = self.s.text_width.map_or(pw, |tw| pw.min((tw - self.flow.get().inset).max(0.0)));
                return el.max_w(cap).self_center();
            }
            return el;
        }
        let filtered = !hidden.is_empty();
        let visible_count = if filtered { visible.len() } else { n };
        let filter_hash = if filtered {
            let mut h = PairHasher::new();
            (n, &hidden).hash(&mut h);
            h.finish()
        } else {
            0
        };
        let need_active = filtered || wire.header_cell.is_some() || self.active_table.borrow().is_some();
        let _guard = need_active.then(|| {
            let next = Rc::new(ActiveTable {
                sub_index,
                visible_cols: filtered.then(|| visible.clone().into_boxed_slice()),
                open: t.open,
                total_count: n,
                visible_count,
                filter_hash,
            });
            ActiveGuard { slot: &self.active_table, prev: self.active_table.replace(Some(next)) }
        });
        let out = if filtered {
            let (ft, fhm, frm) = filter_table(t, head_maps, row_maps, &visible);
            self.table_body(&ft, None, &fhm, &frm, top_level, has_frame)
        } else {
            self.table_body(t, pre_block, head_maps, row_maps, top_level, has_frame)
        };
        drop(_guard);
        let Some(frame_fn) = &wire.frame else {
            return out.finish();
        };
        let tf = TableFrame {
            key: &key,
            sub_index,
            top_level,
            open: t.open,
            row_count: t.rows.len(),
            column_count: n,
            headers: &headers,
            hidden_columns: &hidden,
            collapsed: false,
            overflows: out.overflows,
            has_highlight,
        };
        super::outer_motion(apply_outer(frame_fn(out.el, &tf), out.cap, out.center, out.nudge, out.unmirror), out.live_cols)
    }

    #[inline]
    pub(super) fn wrap_table_header_cell(&self, cell: El, visible_idx: usize, inl: &Inline) -> El {
        let Some(wrap) = self.table_wire.as_ref().and_then(|w| w.header_cell.as_ref()) else {
            return cell;
        };
        let key = self.current_block_key.borrow();
        let active = self.active_table.borrow();
        let (sub_index, column, column_count, open, can_hide) = match active.as_deref() {
            Some(a) => (a.sub_index, a.original_col(visible_idx), a.total_count, a.open, a.visible_count > 1),
            None => (0, visible_idx, 1, false, false),
        };
        let title = unpadded_cow(&inl.text);
        wrap(cell, &TableHeaderCell { key: &key, sub_index, column, column_count, title: &title, open, can_hide })
    }

    #[inline]
    pub(super) fn table_header_digest_extra(&self) -> Option<u64> {
        let Some(wire) = self.table_wire.as_ref().filter(|w| w.header_cell.is_some()) else {
            return Some(0);
        };
        if wire.any_unkeyed() {
            return None;
        }
        let mut h = PairHasher::new();
        let key = self.current_block_key.borrow();
        (1u8, wire.keys(), &**key).hash(&mut h);
        if let Some(a) = self.active_table.borrow().as_deref() {
            (a.sub_index, a.open, a.visible_count, a.filter_hash).hash(&mut h);
        }
        Some(h.finish())
    }

    #[inline]
    pub(super) fn active_table_filter_hash(&self) -> u64 {
        self.active_table.borrow().as_deref().map_or(0, |a| a.filter_hash)
    }
}