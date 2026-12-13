//! Windowed GFM table body rendering (`> 32` rows) backed by [`El::virtual_rows_erased`] and
//! shared zero-shaping row-height estimation.

use std::borrow::Cow;

use super::measure::SAMPLE_ROW_THRESHOLD;
use super::super::render::Flow;
use super::*;

/// Minimum body-row count before [`Markdown::windowed`] virtualizes a GFM table's body rows
/// (matching [`SAMPLE_ROW_THRESHOLD`]).
pub(super) const WINDOW_TABLE_MIN_ROWS: usize = SAMPLE_ROW_THRESHOLD;

/// Zero-shaping outer height estimate (in points) for one GFM table body row.
///
/// Shared between [`TablePlan::estimate_row_height`] (which passes `outer_bottom` for the last
/// piece's closing rule or frame inset) and [`Renderer::windowed_table_rows`] (which passes `0.0`
/// because the frame owns inset padding and the closing rule sits below `vrows`).
#[allow(clippy::too_many_arguments)]
pub(super) fn estimate_table_row_height(
    cells: &[Inline],
    widths: &[f32],
    natural: &[f32],
    style: &MarkdownStyle,
    wrap_anywhere: bool,
    is_last: bool,
    outer_bottom: f32,
) -> f32 {
    let font = style.table_font.unwrap_or(style.body);
    let [x, y] = style.table_pad;
    let mut lines = 1.0f32;
    for (j, (cell, &w)) in cells.iter().zip(widths).enumerate() {
        let pad = if j == 0 && style.table_flush_left { x } else { 2.0 * x };
        let inner = (w - pad).max(1.0);
        let nat = natural.get(j).copied().unwrap_or(0.0);
        // Estimate advances only where the column actually shrank. Respect explicit breaks even
        // in an otherwise single-line column.
        let count = cell
            .text
            .split('\n')
            .map(|line| {
                if w >= nat || (!wrap_anywhere && line.is_ascii() && !line.contains(char::is_whitespace)) {
                    return 1.0;
                }
                (line.chars().count() as f32 * font.size * 0.52 / inner).ceil().max(1.0)
            })
            .sum::<f32>();
        lines = lines.max(count);
    }
    let rule = if style.table_body.is_none() {
        0.5
    } else if is_last {
        0.0
    } else {
        1.0
    };
    lines * font.line_px() + 2.0 * y + rule + outer_bottom
}

/// Backing storage for a windowed table's parsed cells, source maps, and precomputed digests.
/// Top-level tables share the document's `Rc`-backed parse with zero table or string copy.
enum TableData {
    TopLevel {
        blocks: Rc<Vec<Block>>,
        maps: Rc<Vec<BlockMap>>,
        meta: cache::Meta,
        block_idx: usize,
    },
    Nested {
        table: Table,
        head_maps: Vec<SpanMap>,
        row_maps: Vec<Vec<SpanMap>>,
    },
}

impl TableData {
    fn rows(&self) -> Rows<'_> {
        match self {
            Self::TopLevel { blocks, maps, meta, block_idx } => {
                let Block::Table(t) = &blocks[*block_idx] else {
                    unreachable!("windowed top-level table block verified at construction")
                };
                let (head_maps, row_maps) = match maps.get(*block_idx) {
                    Some(BlockMap::Table(m)) => (m.head.as_slice(), m.rows.as_slice()),
                    _ => (&[][..], &[][..]),
                };
                let pre_block = meta.get(*block_idx).map(Rc::as_ref);
                Rows {
                    t,
                    pre_block,
                    pre: pre_block.and_then(memo::PreBlock::table),
                    head_maps,
                    row_maps,
                }
            }
            Self::Nested { table, head_maps, row_maps } => {
                Rows { t: table, pre_block: None, pre: None, head_maps, row_maps }
            }
        }
    }
}

struct WindowedTable {
    cfg: Markdown,
    style: MarkdownStyle,
    sources: Rc<Vec<Source>>,
    tasks: Rc<Vec<Option<(TaskState, usize)>>>,
    data: TableData,
    geom: Geometry,
    est_widths: Option<Box<[f32]>>,
    flow: Flow,
    doc_id: Option<u64>,
    fence_doc: Option<u64>,
    block_idx: usize,
    block_key: Rc<str>,
    tail_para_closed: bool,
    settled_greedy_tail: bool,
    card: bool,
}

impl WindowedTable {
    fn new(
        r: &Renderer<'_>,
        t: &Table,
        head_maps: &[SpanMap],
        row_maps: &[Vec<SpanMap>],
        geom: &Geometry,
        top_level: bool,
        card: bool,
    ) -> Self {
        let block_idx = r.current_top_block.get();
        let data = if top_level
            && let (Some(blocks), Some(maps), Some(meta)) = (&r.doc_blocks, &r.doc_maps, &r.doc_meta)
            && matches!(blocks.get(block_idx), Some(Block::Table(tb)) if std::ptr::eq(tb, t))
        {
            TableData::TopLevel {
                blocks: Rc::clone(blocks),
                maps: Rc::clone(maps),
                meta: Rc::clone(meta),
                block_idx,
            }
        } else {
            TableData::Nested {
                table: t.clone(),
                head_maps: head_maps.to_vec(),
                row_maps: row_maps.to_vec(),
            }
        };
        let est_widths = if geom.fixed.is_some() || r.scroll_wide {
            None
        } else {
            r.s.text_width.or(r.s.prose_width).map(|w| {
                let col_w = if top_level { w } else { r.s.prose_width.map_or(w, |pw| pw.min(w)) };
                let avail = (col_w - r.flow.get().inset - 2.0 * geom.inset).max(0.0);
                auto_layout(&geom.cols.natural, &geom.cols.min, avail, r.s.table_full_width, r.s.table_shrink)
                    .into_boxed_slice()
            })
        };
        Self {
            cfg: r.cfg.clone_for_virtual(),
            style: r.s.clone(),
            sources: Rc::clone(&r.sources),
            tasks: Rc::clone(&r.tasks),
            data,
            geom: geom.clone(),
            est_widths,
            flow: r.flow.get(),
            doc_id: r.doc_id,
            fence_doc: r.fence_doc,
            block_idx,
            block_key: r.current_block_key.borrow().clone(),
            tail_para_closed: r.tail_para_closed,
            settled_greedy_tail: r.settled_greedy_tail,
            card,
        }
    }

    fn renderer(&self) -> Renderer<'_> {
        let mut r = self.cfg.renderer(&self.style, Rc::clone(&self.sources), Rc::clone(&self.tasks));
        r.current_top_block.set(self.block_idx);
        r.current_block_key.replace(Rc::clone(&self.block_key));
        r.doc_id = self.doc_id;
        r.fence_doc = self.fence_doc;
        r.flow.set(self.flow);
        r.tail_para_closed = self.tail_para_closed;
        r.settled_greedy_tail = self.settled_greedy_tail;
        r
    }

    fn estimate_widths(&self) -> &[f32] {
        if let Some(w) = self.geom.widths() {
            w
        } else if let Some(w) = self.est_widths.as_deref() {
            w
        } else {
            &self.geom.cols.natural
        }
    }

    /// Geometry-only estimate version (intentionally excluding row count so streaming appends
    /// with unchanged column widths query only newly appended tail rows in `O(1)`).
    fn estimates_version(&self) -> (u64, u64) {
        let mut h = memo::PairHasher::new();
        let font = self.style.table_font.unwrap_or(self.style.body);
        (
            self.card,
            self.cfg.wrap_anywhere,
            self.style.table_flush_left,
            self.style.table_pad.map(f32::to_bits),
            font.size.to_bits(),
            font.line_px().to_bits(),
        )
            .hash(&mut h);
        let widths = self.estimate_widths();
        widths.len().hash(&mut h);
        for &w in widths {
            w.to_bits().hash(&mut h);
        }
        self.geom.cols.natural.len().hash(&mut h);
        for &w in &self.geom.cols.natural {
            w.to_bits().hash(&mut h);
        }
        h.finish128()
    }

    fn estimate_row(&self, i: usize) -> Option<f32> {
        let rows = self.data.rows().t;
        let cells = rows.rows.get(i)?;
        Some(estimate_table_row_height(
            cells,
            self.estimate_widths(),
            &self.geom.cols.natural,
            &self.style,
            self.cfg.wrap_anywhere,
            i + 1 == rows.rows.len(),
            0.0,
        ))
    }

    fn build_row(&self, i: usize) -> El {
        let data = self.data.rows();
        if i >= data.t.rows.len() {
            return el().w_full();
        }
        let r = self.renderer();
        memo::with_renderer(&r, || {
            let row = data.body(&r, &self.geom, i).row_index(i + 2);
            if self.card {
                row
            } else {
                col().w_full().child(r.table_rule(Some(i), false)).child(row)
            }
        })
    }
}

impl Renderer<'_> {
    pub(super) fn windowed_table_rows(
        &self,
        t: &Table,
        head_maps: &[SpanMap],
        row_maps: &[Vec<SpanMap>],
        geom: &Geometry,
        top_level: bool,
    ) -> El {
        let card = self.s.table_body.is_some();
        let row_count = t.rows.len();
        let body_font = self.body_font();
        let uniform_est = (body_font.line_px() + 2.0 * self.s.table_pad[1] + if card { 1.0 } else { 0.5 }).max(1.0);
        let table_block_idx = self.current_top_block.get();
        let prefix_ver = (self.doc_id, table_block_idx, card);
        let snap = Rc::new(WindowedTable::new(self, t, head_maps, row_maps, geom, top_level, card));
        let geom_est_ver = snap.estimates_version();
        let build_snap = Rc::clone(&snap);
        let est_snap = snap;

        let vrows = col()
            .key("vrows")
            .w_full()
            .role("rowgroup")
            .growth(rune::GrowthSpec::default())
            .virtual_selection_skip_eager(true)
            .virtual_rows_erased(
                row_count,
                uniform_est,
                move |_, i| if card { Cow::Owned(format!("r{i}")) } else { Cow::Owned(format!("vr{i}")) },
                move |_, i| build_snap.build_row(i),
            )
            .virtual_rows_version(prefix_ver)
            .virtual_rows_prefix_version(prefix_ver)
            .virtual_rows_append_only()
            .virtual_row_estimates_erased(move |_, i| est_snap.estimate_row(i))
            .virtual_row_estimates_version(geom_est_ver);

        // Plain non-growth wrapper prevents `RemountBlocker::DirectInGrowth` even when `live_cols`
        // or an enclosing growth container wraps the table.
        col().w_full().child(vrows)
    }
}
