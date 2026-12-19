//! Windowed GFM table body rendering (`> 32` rows) backed by
//! [`El::virtual_rows_erased_key_with`], decoupled `Rc`-chunked row mirroring (so `Parsed` stays
//! uniquely owned for in-place streaming appends), and shared zero-shaping row-height estimation.

use super::measure::SAMPLE_ROW_THRESHOLD;
use super::super::render::Flow;
use super::*;

/// Minimum body-row count before [`Markdown::windowed`] virtualizes a GFM table's body rows
/// (matching [`SAMPLE_ROW_THRESHOLD`]).
pub(in crate::markdown) const WINDOW_TABLE_MIN_ROWS: usize = SAMPLE_ROW_THRESHOLD;

/// Rows per frozen `Rc` chunk in [`MirroredTable`], so streaming appends reuse all settled chunks
/// via `O(N / 64)` `Rc::clone`s without touching `Parsed`'s `Rc<Vec<_>>` buffers.
const MIRROR_CHUNK: usize = 64;

/// Per-runtime byte budget for cached [`MirroredTable`] snapshots.
const MIRROR_CACHE_BYTES: usize = 2 << 20;

/// Stack-formats a windowed table body row key (`"r{i}"` in card mode, `"vr{i}"` otherwise) and
/// passes it to `emit` without allocating (at most 22 UTF-8 bytes on 64-bit targets).
#[inline]
fn with_table_row_key(card: bool, mut index: usize, emit: &mut dyn FnMut(&str)) {
    const _: () = assert!(usize::BITS <= 64);
    let mut buf = [0u8; 24];
    let mut start = buf.len();
    loop {
        start -= 1;
        buf[start] = b'0' + (index % 10) as u8;
        index /= 10;
        if index == 0 {
            break;
        }
    }
    start -= 1;
    buf[start] = b'r';
    if !card {
        start -= 1;
        buf[start] = b'v';
    }
    emit(std::str::from_utf8(&buf[start..]).unwrap_or(""));
}

/// Zero-shaping outer height estimate (in points) for one GFM table body row.
///
/// Shared between [`TablePlan::estimate_row_height`] (which passes `card_divider = !last` and
/// `outer_bottom` for the last piece's closing rule or frame inset) and
/// [`Renderer::windowed_table_rows`] (which passes `card_divider = i > 0` matching the top-edge
/// interior divider and `outer_bottom = 0.0` because the frame owns inset padding and the closing
/// rule sits below `vrows`).
#[allow(clippy::too_many_arguments)]
pub(in crate::markdown) fn estimate_table_row_height(
    cells: &[Inline],
    widths: &[f32],
    natural: &[f32],
    style: &MarkdownStyle,
    wrap_anywhere: bool,
    card_divider: bool,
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
    } else if card_divider {
        1.0
    } else {
        0.0
    };
    lines * font.line_px() + 2.0 * y + rule + outer_bottom
}

/// Immutable per-row snapshot shared across commits inside [`MirroredTable`].
struct MirroredRow {
    cells: Vec<Inline>,
    maps: Vec<SpanMap>,
    pre: Option<memo::PreRow>,
    heap_bytes: usize,
}

impl MirroredRow {
    fn from_row(cells: &[Inline], maps: &[SpanMap], pre: Option<&memo::PreRow>) -> Self {
        let heap_bytes = cells
            .iter()
            .map(|c| c.text.len() + c.spans.len() * 12 + c.links.len() * 40)
            .sum::<usize>()
            + maps.iter().map(|m| m.0.len() * 16 + m.1.len() * 8).sum::<usize>()
            + 64;
        Self { cells: cells.to_vec(), maps: maps.to_vec(), pre: pre.cloned(), heap_bytes }
    }
}

/// Chunked `Rc`-shared table body mirror decoupled from `cache::Parsed`.
///
/// Virtual-row closures hold `Rc<MirroredTable>` instead of `Parsed`'s `Rc<Vec<Block>>` /
/// `Rc<Vec<BlockMap>>` / `Rc<Vec<Rc<PreBlock>>>`, so `Parsed`'s strong counts stay `1` and
/// streaming table appends mutate `Parsed` in place with zero full-document clones.
struct MirroredTable {
    align: Box<[Align]>,
    open: bool,
    chunks: Vec<(Rc<[Rc<MirroredRow>]>, usize)>,
    tail: Vec<Rc<MirroredRow>>,
    len: usize,
    head_digest: (u64, u64),
    content_digest: (u64, u64),
    settled_rows: usize,
    settled_prefix_hash: u64,
    full_prefix_hash: u64,
    /// Bumps whenever an existing row prefix changes (non-append edit, shrink, or replacement).
    prefix_epoch: u64,
    /// Bumps whenever any existing row's content changes (same-width edit or open-tail growth),
    /// invalidating `virtual_row_estimates_version` while staying constant on pure row appends.
    est_epoch: u64,
    heap_bytes: usize,
}

impl MirroredTable {
    #[inline]
    fn row(&self, i: usize) -> Option<&MirroredRow> {
        let chunk_rows = self.chunks.len() * MIRROR_CHUNK;
        if i < chunk_rows {
            Some(self.chunks[i / MIRROR_CHUNK].0[i % MIRROR_CHUNK].as_ref())
        } else {
            self.tail.get(i - chunk_rows).map(Rc::as_ref)
        }
    }
}

struct TableMirrorCache {
    tables: Budget<(u64, u64), Rc<MirroredTable>>,
}

impl TableMirrorCache {
    fn new() -> Self {
        Self { tables: Budget::per_runtime_with_gauge(MIRROR_CACHE_BYTES, &super::super::cache::MARKDOWN_GAUGE) }
    }

    fn rest(&mut self, commit_gen: u64) {
        self.tables.rest_at(commit_gen);
    }

    fn trim_unused(&mut self, commit_gen: u64) {
        self.tables.trim_unused_at(commit_gen);
    }
}

fn mirror_cache_slot() -> Rc<RefCell<TableMirrorCache>> {
    rune::runtime_slot_with_trim(
        TableMirrorCache::new,
        Some(TableMirrorCache::rest),
        Some(TableMirrorCache::trim_unused),
    )
}

fn fallback_prefix_hashes(rows: &[Vec<Inline>], settled_rows: usize) -> (u64, u64, (u64, u64)) {
    let mut acc = 0u64;
    let mut settled_hash = 0u64;
    let mut full = memo::PairHasher::new();
    rows.len().hash(&mut full);
    for (i, cells) in rows.iter().enumerate() {
        let mut rh = memo::PairHasher::new();
        cells.hash(&mut rh);
        let d = rh.finish128();
        d.hash(&mut full);
        let mut sh = memo::PairHasher::new();
        (acc, d).hash(&mut sh);
        acc = sh.finish();
        if i + 1 == settled_rows {
            settled_hash = acc;
        }
    }
    (settled_hash, acc, full.finish128())
}

fn sync_mirrored_table(
    slot_key: Option<(u64, u64)>,
    t: &Table,
    pre_block: Option<&memo::PreBlock>,
    pre: Option<&memo::PreTable>,
    row_maps: &[Vec<SpanMap>],
    streaming: bool,
) -> Rc<MirroredTable> {
    let first_map_offset = row_maps
        .first()
        .and_then(|r| r.first())
        .and_then(|m| m.0.first())
        .map(|e| e.src_start);
    let head_digest = {
        let mut h = memo::PairHasher::new();
        t.align.len().hash(&mut h);
        for a in &t.align {
            (match a {
                Align::Start => 0u8,
                Align::Center => 1u8,
                Align::End => 2u8,
            })
            .hash(&mut h);
        }
        first_map_offset.hash(&mut h);
        match pre {
            Some(pt) => pt.head.digest.hash(&mut h),
            None => t.head.hash(&mut h),
        }
        h.finish128()
    };

    let settled_rows = if t.open && streaming { t.rows.len().saturating_sub(1) } else { t.rows.len() };
    let pt_exact = pre.filter(|pt| pt.rows.len() == t.rows.len());
    let (settled_prefix_hash, full_prefix_hash, content_digest) = match pt_exact {
        Some(pt) => {
            let sh = pt.prefix_hash(settled_rows).unwrap_or(0);
            let fh = pt.prefix_hash(t.rows.len()).unwrap_or(0);
            let cd = pre_block.map_or((fh, t.rows.len() as u64), |pb| pb.digest);
            (sh, fh, cd)
        }
        None => fallback_prefix_hashes(&t.rows, settled_rows),
    };

    let cache = slot_key.map(|_| mirror_cache_slot());
    let prev = slot_key.and_then(|k| cache.as_ref()?.borrow_mut().tables.get(&k).cloned());

    // Fast path 1: O(1) exact hit on unchanged table.
    if let Some(p) = &prev
        && p.head_digest == head_digest
        && p.len == t.rows.len()
        && p.open == t.open
        && p.content_digest == content_digest
    {
        return Rc::clone(p);
    }

    // Fast path 2: O(delta) prefix-invariant streaming append / open-tail continuation.
    type ReusedMirror = (usize, u64, u64, Vec<(Rc<[Rc<MirroredRow>]>, usize)>, Vec<Rc<MirroredRow>>, usize);
    let mut reused: Option<ReusedMirror> = None;
    if let Some(p) = &prev
        && p.head_digest == head_digest
        && p.settled_rows > 0
        && p.settled_rows <= t.rows.len()
        && let Some(pt) = pt_exact
        && pt.prefix_hash(p.settled_rows) == Some(p.settled_prefix_hash)
    {
        let full_prev_unchanged =
            p.len <= t.rows.len() && pt.prefix_hash(p.len) == Some(p.full_prefix_hash);
        let reuse_count = if full_prev_unchanged { p.len } else { p.settled_rows };
        let keep_chunks = (reuse_count / MIRROR_CHUNK).min(p.chunks.len());
        let kept_chunk_rows = keep_chunks * MIRROR_CHUNK;
        let tail_keep = reuse_count.saturating_sub(kept_chunk_rows);
        let chunks = p.chunks[..keep_chunks].to_vec();
        let tail = p.tail[..tail_keep.min(p.tail.len())].to_vec();
        let mut bytes = 128usize;
        for (_, cbytes) in &chunks {
            bytes += *cbytes;
        }
        for r in &tail {
            bytes += std::mem::size_of::<Rc<MirroredRow>>() + r.heap_bytes;
        }
        let prefix_epoch = if t.rows.len() >= p.len { p.prefix_epoch } else { p.prefix_epoch.wrapping_add(1) };
        let est_epoch = if full_prev_unchanged { p.est_epoch } else { p.est_epoch.wrapping_add(1) };
        reused = Some((kept_chunk_rows + tail.len(), prefix_epoch, est_epoch, chunks, tail, bytes));
    }

    let (start_idx, prefix_epoch, est_epoch, mut chunks, mut tail, mut heap_bytes) = match reused {
        Some(r) => r,
        None => {
            let (pe, ee) = match &prev {
                Some(p) => (p.prefix_epoch.wrapping_add(1), p.est_epoch.wrapping_add(1)),
                None => (1, 1),
            };
            (0, pe, ee, Vec::with_capacity(t.rows.len() / MIRROR_CHUNK), Vec::with_capacity(MIRROR_CHUNK), 128)
        }
    };

    for i in start_idx..t.rows.len() {
        let maps = row_maps.get(i).map_or(&[][..], Vec::as_slice);
        let pre_row = pre.and_then(|pt| pt.rows.get(i));
        let row = Rc::new(MirroredRow::from_row(&t.rows[i], maps, pre_row));
        heap_bytes += std::mem::size_of::<Rc<MirroredRow>>() + row.heap_bytes;
        tail.push(row);
    }
    while tail.len() >= MIRROR_CHUNK && (chunks.len() + 1) * MIRROR_CHUNK <= settled_rows {
        let rest = tail.split_off(MIRROR_CHUNK);
        let frozen_chunk = std::mem::replace(&mut tail, rest);
        let cbytes = frozen_chunk.len() * std::mem::size_of::<Rc<MirroredRow>>()
            + frozen_chunk.iter().map(|r| r.heap_bytes).sum::<usize>();
        chunks.push((Rc::from(frozen_chunk.into_boxed_slice()), cbytes));
    }

    let mirrored = Rc::new(MirroredTable {
        align: t.align.clone().into_boxed_slice(),
        open: t.open,
        chunks,
        tail,
        len: t.rows.len(),
        head_digest,
        content_digest,
        settled_rows,
        settled_prefix_hash,
        full_prefix_hash,
        prefix_epoch,
        est_epoch,
        heap_bytes,
    });
    if let (Some(k), Some(cache)) = (slot_key, cache) {
        cache.borrow_mut().tables.insert(k, Rc::clone(&mirrored), mirrored.heap_bytes);
    }
    mirrored
}

struct WindowedTable {
    cfg: Markdown,
    style: MarkdownStyle,
    table: Rc<MirroredTable>,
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
    #[allow(clippy::too_many_arguments)]
    fn new(
        r: &Renderer<'_>,
        t: &Table,
        pre_block: Option<&memo::PreBlock>,
        pre: Option<&memo::PreTable>,
        row_maps: &[Vec<SpanMap>],
        geom: &Geometry,
        top_level: bool,
        card: bool,
    ) -> Self {
        let block_idx = r.current_top_block.get();
        let slot_key = (rune::current_runtime_id() != 0).then(|| {
            let mut h = memo::PairHasher::new();
            (r.doc_id.or(r.fence_doc), block_idx, top_level).hash(&mut h);
            h.finish128()
        });
        let table = sync_mirrored_table(slot_key, t, pre_block, pre, row_maps, r.streaming);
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
            table,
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
        let mut r = self.cfg.renderer(&self.style, Rc::new(Vec::new()), Rc::new(Vec::new()));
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

    /// Estimate version hashing geometry + `est_epoch`: invariant across pure streaming row
    /// appends with unchanged column widths (`O(1)` suffix-only estimate queries), while bumping
    /// immediately on same-width content edits or open-tail content mutations.
    fn estimates_version(&self) -> (u64, u64) {
        let mut h = memo::PairHasher::new();
        let font = self.style.table_font.unwrap_or(self.style.body);
        (
            self.card,
            self.table.est_epoch,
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
        let row = self.table.row(i)?;
        Some(estimate_table_row_height(
            &row.cells,
            self.estimate_widths(),
            &self.geom.cols.natural,
            &self.style,
            self.cfg.wrap_anywhere,
            i > 0,
            0.0,
        ))
    }

    fn build_row(&self, i: usize) -> El {
        let Some(row_data) = self.table.row(i) else {
            return el().w_full();
        };
        let r = self.renderer();
        memo::with_renderer(&r, || {
            let row = r
                .body_row_el(
                    i,
                    self.table.len,
                    self.table.open,
                    &self.table.align,
                    &row_data.cells,
                    &row_data.maps,
                    row_data.pre.as_ref(),
                    &self.geom,
                    true,
                )
                .row_index(i + 2);
            if self.card {
                row
            } else {
                col().w_full().child(r.table_rule(Some(i), false)).child(row)
            }
        })
    }

    /// Plain-text copy across unmounted table body rows (`sr < er`) without building intermediate
    /// rows. Returns `None` for single-row selections, nested-list paths, or when custom inline
    /// text transforms are active so Rune's built-in collector handles them.
    fn copy_rows_range(&self, range: &rune::VirtualDocumentCopyRange) -> Option<String> {
        if !range.list_path().is_empty()
            || self.cfg.emoji.is_some()
            || self.cfg.inline_text.is_some()
            || self.cfg.link_pill.is_some()
        {
            return None;
        }
        let s = range.start();
        let e = range.end();
        let (sr, er) = (s.row_index(), e.row_index());
        if sr >= self.table.len || er >= self.table.len || sr >= er {
            return None;
        }
        let parse_col = |path: &str| {
            path.split('/')
                .rev()
                .find_map(|seg| seg.strip_prefix('c')?.parse::<usize>().ok())
        };
        let sc = parse_col(s.child_path())?;
        let ec = parse_col(e.child_path())?;
        let start_row = self.table.row(sr)?;
        let end_row = self.table.row(er)?;
        let start_tail = start_row.cells.get(sc)?.text.get(s.byte_offset()..)?;
        let end_head = end_row.cells.get(ec)?.text.get(..e.byte_offset())?;

        let mut out = String::new();
        let push_cell = |out: &mut String, first: &mut bool, raw: &str| {
            let clean = unpadded_cow(raw);
            if clean.is_empty() {
                return;
            }
            if !*first {
                out.push('\t');
            }
            out.push_str(&clean);
            *first = false;
        };

        let mut first = true;
        push_cell(&mut out, &mut first, start_tail);
        for cell in start_row.cells.iter().skip(sc + 1) {
            push_cell(&mut out, &mut first, &cell.text);
        }
        for r in (sr + 1)..er {
            let row = self.table.row(r)?;
            let before = out.len();
            if !out.is_empty() {
                out.push('\n');
            }
            let mut rfirst = true;
            for cell in &row.cells {
                push_cell(&mut out, &mut rfirst, &cell.text);
            }
            if rfirst && out.len() > before {
                out.truncate(before);
            }
        }
        let before = out.len();
        if !out.is_empty() {
            out.push('\n');
        }
        let mut efirst = true;
        for cell in end_row.cells.iter().take(ec) {
            push_cell(&mut out, &mut efirst, &cell.text);
        }
        push_cell(&mut out, &mut efirst, end_head);
        if efirst && out.len() > before {
            out.truncate(before);
        }
        (!out.is_empty()).then_some(out)
    }
}

impl Renderer<'_> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn windowed_table_rows(
        &self,
        t: &Table,
        pre_block: Option<&memo::PreBlock>,
        pre: Option<&memo::PreTable>,
        row_maps: &[Vec<SpanMap>],
        geom: &Geometry,
        top_level: bool,
    ) -> El {
        let card = self.s.table_body.is_some();
        let row_count = t.rows.len();
        let body_font = self.body_font();
        let uniform_est = (body_font.line_px() + 2.0 * self.s.table_pad[1] + if card { 1.0 } else { 0.5 }).max(1.0);
        let table_block_idx = self.current_top_block.get();
        let snap = Rc::new(WindowedTable::new(self, t, pre_block, pre, row_maps, geom, top_level, card));
        let prefix_ver = (self.doc_id, table_block_idx, card, snap.table.prefix_epoch);
        let geom_est_ver = snap.estimates_version();
        let build_snap = Rc::clone(&snap);
        let est_snap = Rc::clone(&snap);
        let copy_snap = snap;

        // Capture `RowSource::tracked = true` even inside a plain `rune::memo`; see `blocks/window.rs`.
        let mut vrows = {
            let _tracked = rune_core::tracked::ReadScope::new();
            col()
                .key("vrows")
                .w_full()
                .role("rowgroup")
                .transition(rune::Transition::none())
                .growth(rune::GrowthSpec::default())
                .exact_rows()
                .virtual_selection_skip_eager(true)
                .virtual_rows_erased_key_with(
                    row_count,
                    uniform_est,
                    move |_, i, emit| with_table_row_key(card, i, emit),
                    move |_, i| build_snap.build_row(i),
                )
        }
            .virtual_rows_version(prefix_ver)
            .virtual_rows_prefix_version(prefix_ver)
            .virtual_rows_append_only()
            .virtual_row_estimates_erased(move |_, i| est_snap.estimate_row(i))
            .virtual_row_estimates_version(geom_est_ver);
        if self.selectable {
            let copy_rev = hash_of((
                7u8,
                self.doc_id.or(self.fence_doc),
                table_block_idx,
                copy_snap.table.prefix_epoch,
                copy_snap.table.est_epoch,
            ))
            .max(1);
            vrows = vrows.virtual_document_copy(copy_rev, move |range| copy_snap.copy_rows_range(range));
        }

        // Plain non-growth wrapper prevents `RemountBlocker::DirectInGrowth` even when `live_cols`
        // or an enclosing growth container wraps the table.
        col().w_full().transition(rune::Transition::none()).child(vrows)
    }
}

#[cfg(test)]
mod tests {
    use super::with_table_row_key;

    #[test]
    fn table_row_keys_match_formatted_strings() {
        for i in (0..=70).chain([usize::MAX]) {
            let mut got_card = String::new();
            with_table_row_key(true, i, &mut |k| got_card.push_str(k));
            assert_eq!(got_card, format!("r{i}"));

            let mut got_row = String::new();
            with_table_row_key(false, i, &mut |k| got_row.push_str(k));
            assert_eq!(got_row, format!("vr{i}"));
        }
    }
}
