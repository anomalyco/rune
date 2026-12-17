//! Table column width solving and row-width caching.

use super::*;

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

#[cfg(test)]
pub(super) fn last_tail_scanned() -> bool {
    LAST_TAIL_SCANNED.with(std::cell::Cell::get)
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
    let mut top: Vec<(usize, usize)> = Vec::with_capacity(SAMPLE_TOP_WIDE_PER_COL);
    for col in 0..n {
        top.clear();
        for (i, cells) in rows.iter().enumerate().skip(head_end) {
            let len = cells.get(col).map_or(0, |inl| inl.text.len());
            if len == 0 {
                continue;
            }
            if top.len() < SAMPLE_TOP_WIDE_PER_COL {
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
        indices.extend(top.iter().map(|&(_, i)| i));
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
struct RowWidths {
    natural: Box<[f32]>,
    fit: Box<[f32]>,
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
        TableShrink::WidestFirst => widest_first_widths(natural, fit, avail),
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

struct TableMetricCaches {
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

fn table_caches_slot() -> Rc<RefCell<TableMetricCaches>> {
    rune::runtime_slot_with_trim(
        TableMetricCaches::new,
        Some(TableMetricCaches::rest),
        Some(TableMetricCaches::trim_unused),
    )
}

impl Renderer<'_> {
    fn row_widths(
        &self,
        cells: &[Inline],
        maps: &[SpanMap],
        n: usize,
        font: TextStyle,
        kind: InlineBlockKind,
        color: Color,
    ) -> RowWidths {
        let (mut natural, mut fit) = (vec![0.0f32; n], vec![0.0f32; n]);
        for (j, inl) in cells.iter().take(n).enumerate() {
            if inl.text.is_empty() && self.inline_text.is_none() {
                continue;
            }
            let (resolved, code_ranges) = self.resolve_links_with_code(inl);
            let shortcuts = self.shortcut_hits(&resolved);
            let link_pills = self.resolve_link_pills(&resolved);
            let (mut spans, span_styles) =
                self.spans_resolved_with_shortcuts(&resolved, &code_ranges, &shortcuts, &link_pills, font);
            let images = maps.get(j).map_or(&[][..], |m| &*m.1);
            let mut decor = self.inline_decorations(kind, &resolved, images, &shortcuts, font, color);
            if inl.text.is_empty() && decor.as_ref().is_none_or(|d| d.boxes.is_empty()) {
                continue;
            }
            if let Some(d) = &mut decor {
                spans.append(&mut d.spans);
            }
            // Unrounded, as a browser's table layout sums them; a hair over, so a cell at
            // its column's natural width never wraps its last word.
            let raw_widths = if inl.text.is_empty() {
                (0.0, 0.0)
            } else if span_styles.is_empty() {
                rune::text::content_widths(&inl.text, &spans, font)
            } else {
                rune::text::content_widths_styled(
                    &inl.text,
                    &spans,
                    &span_styles,
                    font,
                    rune::text::RichLayoutOptions::default(),
                )
            };
            let (min, max) = self.emoji_content_widths(inl, font, raw_widths);
            let (min, max) = self.shortcut_content_widths(&resolved, &spans, &shortcuts, font, (min, max));
            let (min, max) =
                self.inline_decorations_content_widths(&resolved, &spans, decor.as_ref(), font, (min, max));
            let (min, max) = self.link_pill_content_widths(&resolved, &spans, &link_pills, font, (min, max));
            // Closed code spans keep their non-hanging `CLOSE` padding in `inl.text`, so
            // `content_widths` already counts it; only a streaming open code span whose
            // closing pad was dropped by `stream::drop_closing_pad` still needs it added.
            let in_outer_or_code_link = |a: usize, b: usize| {
                code_ranges.binary_search(&(a, b)).is_ok() || {
                    let idx = resolved.links.partition_point(|l| l.0 <= a);
                    idx > 0 && {
                        let l = &resolved.links[idx - 1];
                        b <= l.1 && (l.0 < a || b < l.1)
                    }
                }
            };
            let open_end = resolved.spans.iter().any(|c| {
                let (a, b) = (c.0 as usize, c.1 as usize);
                c.2 == Style::Code
                    && b >= resolved.text.len()
                    && !in_outer_or_code_link(a, b)
                    && !shortcuts.iter().any(|h| h.code_range == (a..b))
            });
            let pad = if open_end { self.s.inline_code_pad } else { 0.0 };
            natural[j] = max + pad + 0.01;
            fit[j] = min + pad + 0.01;
        }
        RowWidths { natural: natural.into_boxed_slice(), fit: fit.into_boxed_slice() }
    }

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
        let can_cache = self.can_memo_inline_text();
        let caches = table_caches_slot();
        let (epoch, inline_code_key, fast_key) = if can_cache {
            let epoch = rune::text::font_epoch();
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
                        epoch,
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
            (epoch, inline_code_key, fast_key)
        } else {
            (0, (0, 0, 0, 0, false, self.s.body.family, ""), None)
        };
        // Measure each row once per 128-bit `(cells, font)` key; adding or editing a row reuses
        // the cached widths of every unchanged row.
        let measure_row = |cells: &[Inline],
                           maps: &[SpanMap],
                           rkey: (u64, u64),
                           font: TextStyle,
                           kind: InlineBlockKind,
                           color: Color|
         -> Rc<RowWidths> {
            let hit = if can_cache {
                caches.borrow_mut().row_widths.get(&rkey).cloned().filter(|h| h.natural.len() == n && h.fit.len() == n)
            } else {
                None
            };
            if let Some(hit) = hit {
                return hit;
            }
            let rw = Rc::new(self.row_widths(cells, maps, n, font, kind, color));
            if can_cache && (!open_first || kind == InlineBlockKind::TableHeader) {
                caches.borrow_mut().row_widths.insert(rkey, rw.clone(), 8 * n + 48);
            }
            rw
        };
        #[cfg(test)]
        LAST_TAIL_SCANNED.with(|c| c.set(sampled));
        // Streaming incremental prefix fast path: when rows append (`800 -> 801`), start from the
        // cached prefix maxima and measure only the new rows (`O(delta)`).
        if self.streaming
            && can_cache
            && !sampled
            && !rows.is_empty()
            && let (Some(pb), Some(pt)) = (pre_block, pre.filter(|pt| pt.rows.len() >= rows.len()))
            && self.can_use_pre(pb.flags, pb.links())
            && (pb.links().is_empty()
                || (self.link_look.is_none()
                    && (self.link_pill.is_none() || self.link_keys.link_pill.is_some())))
        {
            let head_rkey = self.table_row_width_key(
                &t.head,
                Some(&pt.head),
                (n, true, self.s.table_head_text),
                head,
                inline_code_key,
                epoch,
            );
            let mut kh = super::memo::PairHasher::new();
            (2u8, self.doc_id.or(self.fence_doc), self.current_top_block.get(), n, head_rkey, body, self.s.text)
                .hash(&mut kh);
            (
                inline_code_key,
                epoch,
                self.link_pill.as_ref().map(|(_, tid)| (*tid, self.link_keys.link_pill)),
                cap.to_bits(),
                self.s.table_pad.map(f32::to_bits),
                head_pad.map(f32::to_bits),
                self.s.table_flush_left,
            )
                .hash(&mut kh);
            if self.inline_text.is_some() {
                let flow = self.flow.get();
                (self.base_hash(), flow.lists, flow.quoted).hash(&mut kh);
            }
            let prefix_key = kh.finish128();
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
            for i in start_idx..rows.len() {
                let rkey = self.table_row_width_key(
                    &rows[i],
                    pt.rows.get(i),
                    (n, false, self.s.text),
                    body,
                    inline_code_key,
                    epoch,
                );
                let rw = measure_row(
                    &rows[i],
                    row_maps.get(i).map_or(&[][..], Vec::as_slice),
                    rkey,
                    body,
                    InlineBlockKind::TableCell,
                    self.s.text,
                );
                if rw.natural.len() == n && rw.fit.len() == n {
                    for j in 0..n {
                        body_natural[j] = body_natural[j].max(rw.natural[j]);
                        body_fit[j] = body_fit[j].max(rw.fit[j]);
                    }
                }
            }
            if let Some(prefix_hash) = pt.prefix_hash(rows.len()) {
                let entry = PrefixWidths {
                    measured: rows.len(),
                    prefix_hash,
                    natural: body_natural.clone().into_boxed_slice(),
                    fit: body_fit.clone().into_boxed_slice(),
                };
                caches.borrow_mut().prefix_widths.insert(prefix_key, entry, 8 * n + 64);
            }
            let head_rw =
                measure_row(&t.head, head_maps, head_rkey, head, InlineBlockKind::TableHeader, self.s.table_head_text);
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
            if let Some(fk) = fast_key {
                caches.borrow_mut().widths.insert(fk, cols.clone(), 12 * n + 64);
            }
            return cols;
        }
        let sample_indices: Option<Vec<usize>> = sampled.then(|| sampled_body_indices(rows, n));
        let measured_body_len = sample_indices.as_ref().map_or(rows.len(), Vec::len);
        let (key, head_rkey, body_rkeys) = if can_cache {
            let head_rkey = self.table_row_width_key(
                &t.head,
                pre.map(|p| &p.head),
                (n, true, self.s.table_head_text),
                head,
                inline_code_key,
                epoch,
            );
            let row_key = |i: usize| {
                self.table_row_width_key(
                    &rows[i],
                    pre.and_then(|p| p.rows.get(i)),
                    (n, false, self.s.text),
                    body,
                    inline_code_key,
                    epoch,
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
        fn fold_rows<'a, 'b>(
            n: usize,
            cap: f32,
            lines: impl IntoIterator<Item = ((u64, u64), &'a [Inline], &'b [SpanMap])>,
            mut measure: impl FnMut((u64, u64), &'a [Inline], &'b [SpanMap]) -> Rc<RowWidths>,
        ) -> (Vec<f32>, Vec<f32>, Vec<f32>) {
            let (mut natural, mut fit) = (vec![0.0f32; n], vec![0.0f32; n]);
            for (rkey, cells, maps) in lines {
                let rw = measure(rkey, cells, maps);
                if rw.natural.len() == n && rw.fit.len() == n {
                    for j in 0..n {
                        natural[j] = natural[j].max(rw.natural[j]);
                        fit[j] = fit[j].max(rw.fit[j]);
                    }
                }
            }
            let min = fit.iter().map(|w| w.min(cap)).collect::<Vec<_>>();
            (natural, min, fit)
        }
        let (head_natural, head_min, head_fit) =
            fold_rows(n, cap, std::iter::once((head_rkey, t.head.as_slice(), head_maps)), |rkey, cells, maps| {
                measure_row(cells, maps, rkey, head, InlineBlockKind::TableHeader, self.s.table_head_text)
            });
        #[cfg(test)]
        LAST_SAMPLED_BODY_ROWS.with(|c| c.set(measured_body_len));
        let (body_natural, body_min, body_fit) = fold_rows(
            n,
            cap,
            body_rkeys.into_iter().enumerate().map(|(pos, rkey)| {
                let i = sample_indices.as_ref().map_or(pos, |indices| indices[pos]);
                (rkey, rows[i].as_slice(), row_maps.get(i).map_or(&[][..], Vec::as_slice))
            }),
            |rkey, cells, maps| measure_row(cells, maps, rkey, body, InlineBlockKind::TableCell, self.s.text),
        );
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
        if can_cache && !open_first {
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
    pub(super) ring: Option<Color>,
    pub(super) fill: Option<Color>,
    pub(super) inset: f32,
    pub(super) fixed: Option<(Vec<f32>, bool)>,
    pub(super) dir: Option<rune::Direction>,
}

impl Geometry {
    pub(super) fn widths(&self) -> Option<&[f32]> {
        self.fixed.as_ref().map(|(w, _)| w.as_slice())
    }
}

impl Renderer<'_> {
    // A later row usually waits for its newline to avoid moving earlier
    // rows. A left-anchored table can spend spare width on words that
    // would otherwise be cut, then on wrapping the last paragraph.
    fn grow_open_row(&self, data: Rows<'_>, cols: &Columns, widths: &mut [f32], spare: f32) -> f32 {
        let t = data.t;
        let n = widths.len();
        if !self.streaming || !t.open || t.rows.len() < 2 || n < 2 {
            return 0.0;
        }
        // Keep the in-progress row out of the settled prefix and row caches.
        let i = t.rows.len() - 1;
        // A word in the open row can still change direction. Only a
        // settled header or body cell can establish the left anchor.
        if !t.head.iter().chain(t.rows[..i].iter().flatten()).any(|c| bidi::inline_dir(c).is_some()) {
            return 0.0;
        }
        let row = &t.rows[i];
        let maps = data.row_maps.get(i).map_or(&[][..], Vec::as_slice);
        let mut open = self.row_widths(row, maps, n, self.body_font(), InlineBlockKind::TableCell, self.s.text);
        let x = self.s.table_pad[0];
        let mut remaining = spare;
        for (j, width) in widths.iter_mut().enumerate() {
            let pad = self.pad_left(j, x) + x;
            open.natural[j] = (open.natural[j] + pad).max(cols.natural[j]);
            open.fit[j] = (open.fit[j] + pad).max(cols.fit[j]);
            let limit = data.pending.filter(|&(col, _)| col == j).map_or(usize::MAX, |(_, at)| at as usize);
            if open.natural[j] <= *width
                || (self.s.table_align && t.align.get(j).copied().unwrap_or_default() != Align::Start)
                || !row.get(j).is_some_and(|c| {
                    parser::prose_chars(c).take_while(|&(i, _)| i < limit).any(|(_, ch)| ch.is_alphabetic())
                })
            {
                continue;
            }
            // Leave a label that fits alone. A point of padding absorbs
            // fractional differences between the header and the body font.
            let word = open.fit[j] > *width + x.min(1.0);
            let last = j == n - 1;
            if !word && !(last && open.natural[j] - pad > 3.0 * (*width - pad).max(1.0)) {
                continue;
            }
            // By the last cell all the projected widths include their
            // padding. Reserve the other columns' share before widening it.
            let target = if last {
                let avail = cols.natural.iter().sum::<f32>() + spare;
                auto_layout(&open.natural, &open.fit, avail, false, self.s.table_shrink)[j]
            } else {
                open.fit[j]
            };
            let extra = (target - *width).clamp(0.0, remaining);
            *width += extra;
            remaining -= extra;
        }
        spare - remaining
    }

    pub(super) fn table_geometry(&self, data: Rows<'_>, top_level: bool) -> Geometry {
        let Rows { t, pre_block, pre, head_maps, row_maps, .. } = data;
        let s = self.s;
        // Only a top-level table under a prose measure centres and breaks out; one in a quote or
        // list stays flush at its indent, inside the measure that caps its container.
        let center = top_level && s.prose_center && s.prose_width.is_some();
        let n = t.align.len().max(t.head.len()).max(1);
        let cols = self.columns(t, pre_block, pre, head_maps, row_maps, n);
        let dir = bidi::table_dir(t);
        let mut total: f32 = cols.natural.iter().sum();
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
        let fixed = s.text_width.filter(|_| self.scroll_wide).map(|w| {
            let col_w = if top_level { w } else { s.prose_width.map_or(w, |pw| pw.min(w)) };
            let text = (col_w - self.flow.get().inset).max(0.0);
            // Centred in a wider column, a table that fits the prose measure keeps that measure so
            // it lines up with the text above and below; one wider than it widens toward the
            // column and breaks out evenly on both sides before it has to scroll.
            let target = match s.prose_width.filter(|_| center) {
                Some(pw) => (total + 2.0 * inset).clamp(pw.min(text), text),
                None => text,
            };
            let avail = (target - 2.0 * inset).max(0.0);
            let mut widths = auto_layout(&cols.natural, &cols.fit, avail, s.table_full_width, s.table_shrink);
            // Only at the document's left edge: a right-anchored frame
            // would move every earlier column as it grew. A list or quote
            // can change the anchor independently of the document.
            if top_level && !center && !s.table_full_width && total < avail
                && !self.flow.get().root_rtl && dir == Some(rune::Direction::Ltr)
            {
                total += self.grow_open_row(data, &cols, &mut widths, avail - total);
            }
            let over = widths.iter().sum::<f32>() > avail + 0.5;
            (widths, over)
        });

        Geometry { cols, total, center, ring, fill, inset, fixed, dir }
    }
}
