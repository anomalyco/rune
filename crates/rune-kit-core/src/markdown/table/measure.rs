//! Table column width solving and row-width caching.

use super::*;

mod batch;
pub(in crate::markdown) use batch::CodeCellTplCache;
pub(super) use batch::RowReq;

/// Estimated bytes of column widths kept beyond the tables on screen.
const WIDTHS_BYTES: usize = 512 << 10;
const ROW_WIDTHS_BYTES: usize = 256 << 10;
const PREFIX_WIDTHS_BYTES: usize = 64 << 10;
/// Settled/non-streaming tables taller than this sample column widths on initial mount instead of
/// shaping every body row upfront.
pub(super) const SAMPLE_ROW_THRESHOLD: usize = 32;
/// Leading body rows always measured when sampling a large table.
const SAMPLE_HEAD_ROWS: usize = 24;
/// Widest byte-length body rows retained per column beyond [`SAMPLE_HEAD_ROWS`].
const SAMPLE_TOP_WIDE_PER_COL: usize = 8;

#[cfg(test)]
thread_local! {
    static LAST_SAMPLED_BODY_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static LAST_TAIL_SCANNED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(super) fn last_sampled_body_rows() -> usize {
    LAST_SAMPLED_BODY_ROWS.with(std::cell::Cell::get)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(super) fn reset_last_sampled_body_rows() {
    LAST_SAMPLED_BODY_ROWS.with(|c| c.set(usize::MAX));
}

#[cfg(test)]
pub(super) fn last_tail_scanned() -> bool {
    LAST_TAIL_SCANNED.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(super) fn row_widths_count() -> usize {
    table_caches_slot().borrow().row_widths.keys().count()
}

#[cfg(test)]
pub(super) fn reset_table_caches() {
    *table_caches_slot().borrow_mut() = TableMetricCaches::new();
}

/// Picks deduplicated, ascending body row indices for large settled tables: the first
/// [`SAMPLE_HEAD_ROWS`] rows plus up to [`SAMPLE_TOP_WIDE_PER_COL`] widest byte-length rows per
/// column from the tail.
pub(super) fn sampled_body_indices(rows: &[Vec<Inline>], n: usize) -> Vec<usize> {
    let head_end = SAMPLE_HEAD_ROWS.min(rows.len());
    let mut indices: Vec<usize> = (0..head_end).collect();
    if head_end >= rows.len() || n == 0 {
        return indices;
    }
    // Iterate present cells per row so sparse wide tables stay `O(actual_cells)` instead of
    // scanning `rows * cols` absent trailing slots.
    let mut tops: Vec<Vec<(usize, usize)>> = (0..n).map(|_| Vec::new()).collect();
    for (i, cells) in rows.iter().enumerate().skip(head_end) {
        for (col, inl) in cells.iter().take(n).enumerate() {
            let len = inl.text.len();
            if len == 0 {
                continue;
            }
            let top = &mut tops[col];
            if top.len() < SAMPLE_TOP_WIDE_PER_COL {
                if top.is_empty() {
                    top.reserve(SAMPLE_TOP_WIDE_PER_COL);
                }
                top.push((len, i));
                if top.len() == SAMPLE_TOP_WIDE_PER_COL {
                    top.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
                }
            } else if let Some(&last) = top.last()
                && len > last.0
            {
                top.pop();
                let pos = top.partition_point(|&(l, r)| l > len || (l == len && r < i));
                top.insert(pos, (len, i));
            }
        }
    }
    for top in tops {
        indices.extend(top.into_iter().map(|(_, i)| i));
    }
    indices.sort_unstable();
    indices.dedup();
    indices
}

/// Per column: the content's width on one line and its longest word (capped, then whole),
/// padding included.
#[derive(Debug)]
pub(super) struct Columns {
    pub(super) natural: Vec<f32>,
    pub(super) min: Vec<f32>,
    pub(super) fit: Vec<f32>,
}

/// One row's unpadded `natural` and `fit` widths per column, cached so adding or editing a row
/// measures only that row rather than every settled row in the table.
pub(super) struct RowWidths {
    pub(super) natural: Box<[f32]>,
    pub(super) fit: Box<[f32]>,
}

/// Water-filling widths for [`TableShrink::WidestFirst`]: finds the common cap `t` so each column
/// gets `t.clamp(lo, hi)` summing to `avail` (CSS Flexbox §9.7 freeze loop).
pub(in crate::markdown) fn widest_first_widths(natural: &[f32], fit: &[f32], avail: f32) -> Vec<f32> {
    let n = natural.len();
    let mut out = vec![0.0; n];
    let mut frozen = vec![false; n];
    let mut rem_avail = avail;
    let mut rem_count = n;
    while rem_count > 0 {
        let share = rem_avail / rem_count as f32;
        let (mut min_excess, mut max_excess) = (0.0f32, 0.0f32);
        for j in 0..n {
            if frozen[j] {
                continue;
            }
            let (lo, hi) = (fit[j].min(natural[j]), natural[j]);
            if share < lo {
                min_excess += lo - share;
            } else if share > hi {
                max_excess += share - hi;
            }
        }
        let net = min_excess - max_excess;
        let mut changed = false;
        for j in 0..n {
            if frozen[j] {
                continue;
            }
            let (lo, hi) = (fit[j].min(natural[j]), natural[j]);
            let freeze = if net > 0.0 {
                (share < lo).then_some(lo)
            } else if net < 0.0 {
                (share > hi).then_some(hi)
            } else {
                (share <= lo || share >= hi).then(|| share.clamp(lo, hi))
            };
            if let Some(w) = freeze {
                out[j] = w;
                frozen[j] = true;
                rem_avail -= w;
                rem_count -= 1;
                changed = true;
            }
        }
        if !changed {
            for j in 0..n {
                if !frozen[j] {
                    out[j] = share.clamp(fit[j].min(natural[j]), natural[j]);
                }
            }
            break;
        }
    }
    out
}

/// A browser's automatic table layout (`table-layout: auto`) in `avail` points: columns in
/// proportion to their widest content when it all fits (`full`, a `width: 100%` table) or at
/// it (an auto-width one); between their narrowest and widest, by `shrink`, when only the
/// narrowest fits; and at their narrowest otherwise, overflowing.
pub(in crate::markdown) fn auto_layout(
    natural: &[f32],
    fit: &[f32],
    avail: f32,
    full: bool,
    shrink: TableShrink,
) -> Vec<f32> {
    let (widest, narrowest): (f32, f32) = (natural.iter().sum(), fit.iter().sum());
    if widest <= avail {
        let k = if full && widest > 0.0 { avail / widest } else { 1.0 };
        return natural.iter().map(|w| w * k).collect();
    }
    if narrowest >= avail || widest <= narrowest {
        return fit.to_vec();
    }
    match shrink {
        TableShrink::Proportional => {
            let k = (avail - narrowest) / (widest - narrowest);
            natural.iter().zip(fit).map(|(w, f)| f + (w - f).max(0.0) * k).collect()
        }
        TableShrink::WidestFirst | TableShrink::Optimal => widest_first_widths(natural, fit, avail),
    }
}

/// Unpadded column maxima over a streaming table's measured prefix. Check its hash before
/// extending it: the first row can contribute while its text is still changing.
#[derive(Clone)]
struct PrefixWidths {
    measured: usize,
    prefix_hash: u64,
    natural: Box<[f32]>,
    fit: Box<[f32]>,
}

pub(super) struct TableMetricCaches {
    widths: Budget<(u64, u64), Rc<Columns>>,
    row_widths: Budget<(u64, u64), Rc<RowWidths>>,
    prefix_widths: Budget<(u64, u64), PrefixWidths>,
}

impl TableMetricCaches {
    fn new() -> Self {
        Self {
            widths: Budget::per_runtime_with_gauge(WIDTHS_BYTES, &super::super::cache::MARKDOWN_GAUGE),
            row_widths: Budget::per_runtime_with_gauge(ROW_WIDTHS_BYTES, &super::super::cache::MARKDOWN_GAUGE),
            prefix_widths: Budget::per_runtime_with_gauge(PREFIX_WIDTHS_BYTES, &super::super::cache::MARKDOWN_GAUGE),
        }
    }

    fn rest(&mut self, commit_gen: u64) {
        self.widths.rest_at(commit_gen);
        self.row_widths.rest_at(commit_gen);
        self.prefix_widths.rest_at(commit_gen);
    }

    fn trim_unused(&mut self, commit_gen: u64) {
        self.widths.trim_unused_at(commit_gen);
        self.row_widths.trim_unused_at(commit_gen);
        self.prefix_widths.trim_unused_at(commit_gen);
    }
}

pub(super) fn table_caches_slot() -> Rc<RefCell<TableMetricCaches>> {
    rune::runtime_slot_with_trim(
        TableMetricCaches::new,
        Some(TableMetricCaches::rest),
        Some(TableMetricCaches::trim_unused),
    )
}

impl Renderer<'_> {
    /// Column widths from the header and body, cached by content and font. Non-streaming tables taller than
    /// [`SAMPLE_ROW_THRESHOLD`] sample the leading rows plus the widest byte-length tail rows per
    /// column so initial mount avoids shaping every row upfront.
    pub(super) fn columns(
        &self,
        t: &Table,
        pre_block: Option<&super::memo::PreBlock>,
        pre: Option<&super::memo::PreTable>,
        head_maps: &[SpanMap],
        row_maps: &[Vec<SpanMap>],
        n: usize,
    ) -> Rc<Columns> {
        let (head, body) = (self.head_font(), self.body_font());
        // Hold the columns steady for earlier rows. With no earlier row, use the text
        // already here instead of wrapping it to the headers until the first newline.
        let open = self.streaming && t.open;
        let hold_tail = open && t.rows.len() > 1;
        // Replace the prefix entry as the first row grows. Don't also keep every
        // partial value in the content-keyed row and table caches.
        let open_first = open && t.rows.len() == 1;
        let rows = if hold_tail { &t.rows[..t.rows.len() - 1] } else { t.rows.as_slice() };
        let sampled = !self.streaming && rows.len() > SAMPLE_ROW_THRESHOLD;
        let cap = self.s.table_min_column;
        let head_pad = self.head_pad();
        if !self.streaming && !self.allow_inner_memo && !sampled && self.s.text_width.is_none() {
            #[cfg(test)]
            {
                LAST_TAIL_SCANNED.with(|c| c.set(false));
                LAST_SAMPLED_BODY_ROWS.with(|c| c.set(rows.len()));
            }
            return self.measure_columns_direct(&t.head, head_maps, rows, row_maps, n, head, body, cap, head_pad[0]);
        }
        let can_cache = self.can_memo_inline_text();
        let caches = table_caches_slot();
        let pre_epoch = rune::text::font_epoch();
        let pre_metrics = can_cache.then(crate::metrics_key).flatten();
        let (inline_code_key, fast_key) = if let Some(mk) = pre_metrics {
            let inline_code_key = (
                self.s.inline_code_scale.to_bits(),
                self.s.inline_code_weight.to_bits(),
                self.s.inline_code_pad.to_bits(),
                self.s.strong_weight.to_bits(),
                self.s.shortcut_keycaps,
                self.s.body.family,
                self.s.code_block.features,
            );
            // Check the O(1) pre-digest width cache BEFORE scanning tail rows so repeat lookups
            // avoid O(rows * cols) byte-length scans and per-row hashing.
            let fast_key = (!open)
                .then_some(pre_block)
                .flatten()
                .filter(|pb| pb.table().is_some_and(|pt| pt.rows.len() == rows.len()))
                .and_then(|pb| {
                    self.table_widths_fast_key(
                        pb,
                        n,
                        sampled,
                        rows.len(),
                        head,
                        body,
                        inline_code_key,
                        mk,
                        cap,
                        head_pad,
                    )
                });
            if let Some(fk) = fast_key
                && let Some(hit) = caches
                    .borrow_mut()
                    .widths
                    .get(&fk)
                    .cloned()
                    .filter(|h| h.natural.len() == n && h.min.len() == n && h.fit.len() == n)
            {
                #[cfg(test)]
                {
                    LAST_SAMPLED_BODY_ROWS.with(|c| c.set(0));
                    LAST_TAIL_SCANNED.with(|c| c.set(false));
                }
                return hit;
            }
            (inline_code_key, fast_key)
        } else {
            ((0, 0, 0, 0, false, self.s.body.family, ""), None)
        };
        let mut settled_cache: Option<bool> = None;
        let mut is_settled = || -> bool {
            *settled_cache.get_or_insert_with(|| pre_metrics.is_some() && crate::settled_metrics_key(pre_epoch) == pre_metrics)
        };
        let has_metrics = pre_metrics.is_some();
        #[cfg(test)]
        LAST_TAIL_SCANNED.with(|c| c.set(sampled));
        // Streaming incremental prefix fast path: when rows append (`800 -> 801`), start from the
        // cached prefix maxima and measure only the new rows (`O(delta)`).
        if self.streaming
            && !sampled
            && !rows.is_empty()
            && let Some(mk) = pre_metrics
            && let (Some(pb), Some(pt)) = (pre_block, pre.filter(|pt| pt.rows.len() >= rows.len()))
            && self.can_use_pre(pb.flags, pb.links())
            && (pb.links().is_empty()
                || (self.link_look.is_none()
                    && (self.link_pill.is_none() || self.link_keys.link_pill.is_some())
                    && (self.link_mark.is_none() || self.link_keys.link_mark.is_some())))
        {
            let head_rkey = self.table_row_width_key(
                &t.head,
                Some(&pt.head),
                (n, true, self.s.table_head_text),
                head,
                inline_code_key,
                mk,
            );
            let make_prefix_key = |key_mk: crate::MetricsKey, key_head_rkey| {
                let mut kh = super::memo::PairHasher::new();
                (2u8, self.doc_id.or(self.fence_doc), self.current_top_block.get(), n, key_head_rkey, body, self.s.text)
                    .hash(&mut kh);
                (
                    inline_code_key,
                    key_mk,
                    self.link_pill.as_ref().map(|(_, tid)| (*tid, self.link_keys.link_pill)),
                    self.link_mark.as_ref().map(|(_, tid)| (*tid, self.link_keys.link_mark)),
                    self.s.link_icon.map(|v| v.map(f32::to_bits)),
                    cap.to_bits(),
                    self.s.table_pad.map(f32::to_bits),
                    head_pad.map(f32::to_bits),
                    self.s.table_flush_left,
                    self.word_break,
                )
                    .hash(&mut kh);
                if self.inline_text.is_some() {
                    let flow = self.flow.get();
                    (self.base_hash(), flow.lists, flow.quoted, flow.alert).hash(&mut kh);
                }
                kh.finish128()
            };
            let prefix_key = make_prefix_key(mk, head_rkey);
            let cached = caches.borrow_mut().prefix_widths.get(&prefix_key).cloned().filter(|c| {
                c.measured <= rows.len()
                    && c.natural.len() == n
                    && c.fit.len() == n
                    && pt.prefix_hash(c.measured) == Some(c.prefix_hash)
            });
            let (start_idx, mut body_natural, mut body_fit) = match cached {
                Some(c) => (c.measured, c.natural.into_vec(), c.fit.into_vec()),
                None => (0, vec![0.0f32; n], vec![0.0f32; n]),
            };
            #[cfg(test)]
            LAST_SAMPLED_BODY_ROWS.with(|c| c.set(rows.len() - start_idx));
            let delta = rows.len() - start_idx;
            let mut reqs = Vec::with_capacity(delta + 1);
            for i in start_idx..rows.len() {
                let rkey = self.table_row_width_key(
                    &rows[i],
                    pt.rows.get(i),
                    (n, false, self.s.text),
                    body,
                    inline_code_key,
                    mk,
                );
                reqs.push(RowReq {
                    rkey,
                    cells: &rows[i],
                    maps: row_maps.get(i).map_or(&[][..], Vec::as_slice),
                    font: body,
                    kind: InlineBlockKind::TableCell,
                    color: self.s.text,
                    store: !open_first,
                });
            }
            reqs.push(RowReq {
                rkey: head_rkey,
                cells: &t.head,
                maps: head_maps,
                font: head,
                kind: InlineBlockKind::TableHeader,
                color: self.s.table_head_text,
                store: true,
            });
            let pre_inv = (start_idx == 0).then(rune::text::metrics_invalidation_epoch).flatten();
            let measured = self.measure_rows_batched(&reqs, n, head, body, true, &caches, &mut is_settled);
            for rw in &measured[..delta] {
                if rw.natural.len() == n && rw.fit.len() == n {
                    for j in 0..n {
                        body_natural[j] = body_natural[j].max(rw.natural[j]);
                        body_fit[j] = body_fit[j].max(rw.fit[j]);
                    }
                }
            }
            let head_rw = &measured[delta];
            let head_min: Vec<f32> = head_rw.fit.iter().map(|w| w.min(cap)).collect();
            let body_min: Vec<f32> = body_fit.iter().map(|w| w.min(cap)).collect();
            let [head_x, body_x] = [self.head_pad()[0], self.s.table_pad[0]];
            let padded = |h: &[f32], b: &[f32]| -> Vec<f32> {
                (0..n)
                    .map(|j| (h[j] + self.pad_left(j, head_x) + head_x).max(b[j] + self.pad_left(j, body_x) + body_x))
                    .collect()
            };
            let cols = Rc::new(Columns {
                natural: padded(&head_rw.natural, &body_natural),
                min: padded(&head_min, &body_min),
                fit: padded(&head_rw.fit, &body_fit),
            });
            let prefix_hash = pt.prefix_hash(rows.len());
            // Keep a cold full prefix pass (`start_idx == 0`) under `post_mk` when only purely
            // additive lazy font-slot loads (such as bundled Inter header weights) bumped
            // `metrics_stamp` without advancing `metrics_invalidation_epoch`.
            let store_mk = if !(prefix_hash.is_some() || fast_key.is_some()) {
                None
            } else if is_settled() {
                Some(mk)
            } else {
                crate::settled_metrics_key(pre_epoch).filter(|_| {
                    pre_inv.is_some() && pre_inv == rune::text::metrics_invalidation_epoch()
                })
            };
            if let Some(store_mk) = store_mk {
                let (store_prefix_key, store_fast_key) = if store_mk == mk {
                    (prefix_key, fast_key)
                } else {
                    let post_head_rkey = self.table_row_width_key(
                        &t.head,
                        Some(&pt.head),
                        (n, true, self.s.table_head_text),
                        head,
                        inline_code_key,
                        store_mk,
                    );
                    let post_fk = fast_key.and_then(|_| {
                        self.table_widths_fast_key(
                            pb, n, sampled, rows.len(), head, body, inline_code_key, store_mk, cap, head_pad,
                        )
                    });
                    (make_prefix_key(store_mk, post_head_rkey), post_fk)
                };
                let mut guard = caches.borrow_mut();
                if let Some(prefix_hash) = prefix_hash {
                    let entry = PrefixWidths {
                        measured: rows.len(),
                        prefix_hash,
                        natural: body_natural.into_boxed_slice(),
                        fit: body_fit.into_boxed_slice(),
                    };
                    guard.prefix_widths.insert(store_prefix_key, entry, 8 * n + 64);
                }
                if let Some(fk) = store_fast_key {
                    guard.widths.insert(fk, cols.clone(), 12 * n + 64);
                }
            }
            return cols;
        }
        let sample_indices: Option<Vec<usize>> = sampled.then(|| sampled_body_indices(rows, n));
        let measured_body_len = sample_indices.as_ref().map_or(rows.len(), Vec::len);
        let (key, head_rkey, body_rkeys) = if let Some(mk) = pre_metrics {
            let head_rkey = self.table_row_width_key(
                &t.head,
                pre.map(|p| &p.head),
                (n, true, self.s.table_head_text),
                head,
                inline_code_key,
                mk,
            );
            let row_key = |i: usize| {
                self.table_row_width_key(
                    &rows[i],
                    pre.and_then(|p| p.rows.get(i)),
                    (n, false, self.s.text),
                    body,
                    inline_code_key,
                    mk,
                )
            };
            let body_rkeys: Vec<(u64, u64)> = match &sample_indices {
                Some(indices) => indices.iter().map(|&i| row_key(i)).collect(),
                None => (0..rows.len()).map(row_key).collect(),
            };
            let key = if let Some(fk) = fast_key {
                fk
            } else {
                let mut kh = super::memo::PairHasher::new();
                (
                    0u8,
                    n,
                    sampled,
                    rows.len(),
                    sample_indices.as_deref(),
                    head_rkey,
                    &body_rkeys,
                    cap.to_bits(),
                    self.s.table_pad.map(f32::to_bits),
                    head_pad.map(f32::to_bits),
                    self.s.table_flush_left,
                )
                    .hash(&mut kh);
                let key = kh.finish128();
                let hit = caches
                    .borrow_mut()
                    .widths
                    .get(&key)
                    .cloned()
                    .filter(|h| h.natural.len() == n && h.min.len() == n && h.fit.len() == n);
                if let Some(hit) = hit {
                    #[cfg(test)]
                    LAST_SAMPLED_BODY_ROWS.with(|c| c.set(0));
                    return hit;
                }
                key
            };
            (key, head_rkey, body_rkeys)
        } else {
            ((0, 0), (0, 0), vec![(0, 0); measured_body_len])
        };
        #[cfg(test)]
        LAST_SAMPLED_BODY_ROWS.with(|c| c.set(measured_body_len));
        let mut reqs = Vec::with_capacity(1 + body_rkeys.len());
        reqs.push(RowReq {
            rkey: head_rkey,
            cells: &t.head,
            maps: head_maps,
            font: head,
            kind: InlineBlockKind::TableHeader,
            color: self.s.table_head_text,
            store: true,
        });
        for (pos, rkey) in body_rkeys.into_iter().enumerate() {
            let i = sample_indices.as_ref().map_or(pos, |indices| indices[pos]);
            reqs.push(RowReq {
                rkey,
                cells: &rows[i],
                maps: row_maps.get(i).map_or(&[][..], Vec::as_slice),
                font: body,
                kind: InlineBlockKind::TableCell,
                color: self.s.text,
                store: !open_first,
            });
        }
        let measured = self.measure_rows_batched(&reqs, n, head, body, has_metrics, &caches, &mut is_settled);
        let head_rw = &measured[0];
        let (mut head_natural, mut head_fit) = (vec![0.0f32; n], vec![0.0f32; n]);
        if head_rw.natural.len() == n && head_rw.fit.len() == n {
            head_natural.copy_from_slice(&head_rw.natural);
            head_fit.copy_from_slice(&head_rw.fit);
        }
        let head_min: Vec<f32> = head_fit.iter().map(|w| w.min(cap)).collect();
        let (mut body_natural, mut body_fit) = (vec![0.0f32; n], vec![0.0f32; n]);
        for rw in &measured[1..] {
            if rw.natural.len() == n && rw.fit.len() == n {
                for j in 0..n {
                    body_natural[j] = body_natural[j].max(rw.natural[j]);
                    body_fit[j] = body_fit[j].max(rw.fit[j]);
                }
            }
        }
        let body_min: Vec<f32> = body_fit.iter().map(|w| w.min(cap)).collect();
        let [head_x, body_x] = [self.head_pad()[0], self.s.table_pad[0]];
        let has_body = !rows.is_empty();
        let padded = |h: &[f32], b: &[f32]| -> Vec<f32> {
            (0..n)
                .map(|j| {
                    let head = h[j] + self.pad_left(j, head_x) + head_x;
                    if has_body { head.max(b[j] + self.pad_left(j, body_x) + body_x) } else { head }
                })
                .collect()
        };
        let cols = Rc::new(Columns {
            natural: padded(&head_natural, &body_natural),
            min: padded(&head_min, &body_min),
            fit: padded(&head_fit, &body_fit),
        });
        if !open_first && is_settled() {
            caches.borrow_mut().widths.insert(key, cols.clone(), 12 * n + 64);
        }
        cols
    }
}
#[derive(Clone)]
pub(super) struct Geometry {
    pub(super) cols: Rc<Columns>,
    pub(super) total: f32,
    pub(super) center: bool,
    /// How far a centred table moves off the column's middle, in points (positive toward the
    /// right), so a table narrower than the prose measure starts at its edge; see
    /// [`start_at_measure`].
    pub(super) nudge: f32,
    pub(super) ring: Option<Color>,
    pub(super) fill: Option<Color>,
    pub(super) inset: f32,
    pub(super) fixed: Option<(Vec<f32>, bool)>,
    pub(super) dir: Option<rune::Direction>,
    pub(super) optimal: Option<Box<optimal::OptimalGeom>>,
}

impl Geometry {
    pub(super) fn widths(&self) -> Option<&[f32]> {
        self.fixed.as_ref().map(|(w, _)| w.as_slice())
    }

    #[inline]
    pub(super) fn row_digest(&self) -> u64 {
        self.optimal.as_deref().map_or(0, |o| o.digest)
    }

    /// Row-memo digest for `TableShrink::Optimal`, mixing the settled [`crate::MetricsKey`]
    /// because `collect_no_wrap_ranges` measures tokens via `rune::text::measure` inside the
    /// cached row. Returns `None` while font metrics are unsettled.
    #[inline]
    pub(super) fn row_memo_digest(&self) -> Option<u64> {
        let Some(o) = self.optimal.as_deref() else { return Some(0) };
        Some(hash_of((o.digest, o.metrics?)))
    }

    #[inline]
    pub(super) fn live_cols(&self, r: &Renderer<'_>) -> bool {
        r.has_streaming_motion() || (self.optimal.is_some() && r.streaming_motion)
    }
}

impl Renderer<'_> {
    pub(super) fn table_geometry(&self, data: Rows<'_>, top_level: bool) -> Geometry {
        let Rows { t, pre_block, pre, head_maps, row_maps } = data;
        let s = self.s;
        // Only a top-level table under a prose measure centres and breaks out; one in a quote or
        // list stays flush at its indent, inside the measure that caps its container.
        let center = top_level && s.prose_center && s.prose_width.is_some();
        let n = t.align.len().max(t.head.len()).max(1);
        let cols = self.columns(t, pre_block, pre, head_maps, row_maps, n);
        let total: f32 = cols.natural.iter().sum();
        // Without an outline the corners stay square, so the rules run the full width, and no
        // border inset moves the cells off the text around the table. Either way columns too
        // wide to fit stop at the frame.
        let (ring, fill, inset) = match (s.table_frame, s.table_outline) {
            (Some(f), _) => (Some(f.ring), Some(f.fill), f.pad.max(0.5)),
            (None, Some(outline)) => (Some(outline), None, 0.5),
            (None, None) => (None, None, 0.0),
        };
        // Sized exactly in the known text width, the rows scroll inside a frame that stays put,
        // as a web page's `overflow-x: auto` wrapper keeps its fill and ring while the table
        // inside it scrolls.
        let dir = pre_block.map_or_else(|| bidi::table_dir(t), |pb| pb.dir);
        if s.table_shrink == TableShrink::Optimal
            && self.scroll_wide
            && let Some(w) = s.text_width
        {
            let col_w = if top_level { w } else { s.nested_wide_column_width(w) };
            let text = (col_w - self.flow.get().inset).max(0.0);
            let out = self.solve_optimal(data, n, text, inset, top_level, center, dir);
            return Geometry {
                cols,
                total,
                center,
                nudge: out.nudge,
                ring,
                fill,
                inset,
                fixed: Some((out.widths, out.over)),
                dir,
                optimal: Some(out.geom),
            };
        }
        let fixed = s.text_width.filter(|_| self.scroll_wide).map(|w| {
            let col_w = if top_level { w } else { s.nested_wide_column_width(w) };
            let text = (col_w - self.flow.get().inset).max(0.0);
            // In a wider column, a table that fits the prose measure keeps that measure (or hugs
            // its content at the measure's start edge, see `start_at_measure`) so it lines up with
            // the text above and below; one wider than it widens toward the column and breaks out
            // evenly on both sides before it has to scroll.
            let target = match s.prose_width.filter(|_| center) {
                Some(pw) => (total + 2.0 * inset).clamp(pw.min(text), text),
                None => text,
            };
            let avail = (target - 2.0 * inset).max(0.0);
            let widths = auto_layout(&cols.natural, &cols.fit, avail, s.table_full_width, s.table_shrink);
            let over = widths.iter().sum::<f32>() > avail + 0.5;
            let card = widths.iter().sum::<f32>() + 2.0 * inset;
            (widths, over, text, card)
        });
        let nudge = match (fixed.as_ref(), s.prose_width.filter(|_| center)) {
            (Some(&(_, _, text, card)), Some(pw)) => {
                let hang = if s.table_hang_text { inset + self.pad_left(0, s.table_pad[0]) } else { 0.0 };
                let off = match s.table_bleed {
                    TableBleed::Symmetric => start_at_measure(text, pw, card, hang),
                    TableBleed::EndFirst => optimal::end_first_nudge(text, pw, card, hang, None),
                };
                if dir == Some(rune::Direction::Rtl) { -off } else { off }
            }
            _ => 0.0,
        };
        let fixed = fixed.map(|(widths, over, _, _)| (widths, over));

        Geometry { cols, total, center, nudge, ring, fill, inset, fixed, dir, optimal: None }
    }
}

/// How far a `card`-wide table moves from the middle of a `text`-wide column toward its end (a
/// negative value moves it toward the start) so that, while it fits a centred `measure`, its start
/// edge lines up with the measure's, less `hang` points it reaches into the start gutter (as far as
/// the gutter allows). A table wider than the measure stays centred, breaking out evenly on both
/// sides.
pub(in crate::markdown) fn start_at_measure(text: f32, measure: f32, card: f32, hang: f32) -> f32 {
    let measure = measure.min(text);
    let hang = hang.clamp(0.0, (text - measure) * 0.5);
    if card < measure { (card - measure) * 0.5 - hang } else { 0.0 }
}
