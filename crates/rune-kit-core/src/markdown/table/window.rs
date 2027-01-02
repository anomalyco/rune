//! Windowed GFM table body rendering (`> 32` rows) backed by
//! [`El::virtual_rows_erased_key_with`], decoupled `Rc`-chunked row mirroring (so `Parsed` stays
//! uniquely owned for in-place streaming appends), and shared zero-shaping row-height estimation.

use super::measure::SAMPLE_ROW_THRESHOLD;
use super::super::render::Flow;
use super::super::render::window_math::{WindowMathScope, table_has_math};
use super::*;

/// Minimum body-row count before [`Markdown::windowed`] virtualizes a GFM table's body rows
/// (matching [`SAMPLE_ROW_THRESHOLD`]).
pub(in crate::markdown) const WINDOW_TABLE_MIN_ROWS: usize = SAMPLE_ROW_THRESHOLD;

/// Rows per frozen `Rc` chunk in [`MirroredTable`], so streaming appends reuse all settled chunks
/// via `O(N / 64)` `Rc::clone`s without touching `Parsed`'s `Rc<Vec<_>>` buffers.
const MIRROR_CHUNK: usize = 64;

/// Per-runtime byte budget for cached [`MirroredTable`] snapshots.
const MIRROR_CACHE_BYTES: usize = 2 << 20;

/// Returns a thread-local empty `Rc<Vec<Source>>` so mounting a windowed table row avoids
/// allocating a throwaway `Rc` wrapper per row.
#[inline]
fn empty_sources() -> Rc<Vec<Source>> {
    rune_core::tls::thread_local! {
        static EMPTY_SOURCES: Rc<Vec<Source>> = Rc::new(Vec::new());
    }
    EMPTY_SOURCES.try_with(Rc::clone).unwrap_or_else(|_| Rc::new(Vec::new()))
}

/// Returns a thread-local empty `Rc<Vec<Option<(TaskState, usize)>>>` so mounting a windowed table
/// row avoids allocating a throwaway `Rc` wrapper per row.
#[inline]
fn empty_tasks() -> Rc<Vec<Option<(TaskState, usize)>>> {
    rune_core::tls::thread_local! {
        static EMPTY_TASKS: Rc<Vec<Option<(TaskState, usize)>>> = Rc::new(Vec::new());
    }
    EMPTY_TASKS.try_with(Rc::clone).unwrap_or_else(|_| Rc::new(Vec::new()))
}

#[cfg(test)]
thread_local! {
    static ESTIMATE_COMPUTES: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
pub(super) fn reset_estimate_computes() {
    ESTIMATE_COMPUTES.set(0);
}

#[cfg(test)]
pub(super) fn estimate_computes() -> usize {
    ESTIMATE_COMPUTES.get()
}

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
    estimate_table_row_height_padded(cells, widths, natural, style, wrap_anywhere, card_divider, outer_bottom, None)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn estimate_table_row_height_padded(
    cells: &[Inline],
    widths: &[f32],
    natural: &[f32],
    style: &MarkdownStyle,
    wrap_anywhere: bool,
    card_divider: bool,
    outer_bottom: f32,
    opt: Option<&optimal::OptimalGeom>,
) -> f32 {
    let font = style.table_font.unwrap_or(style.body);
    let [x, y] = style.table_pad;
    let wrap_anywhere = wrap_anywhere || opt.is_some();
    let mut lines = 1.0f32;
    for (j, (cell, &w)) in cells.iter().zip(widths).enumerate() {
        let pad = match opt {
            Some(o) => o.pad_l.get(j).copied().unwrap_or(x) + o.pad_r.get(j).copied().unwrap_or(x),
            None if j == 0 && style.table_flush_left => x,
            None => 2.0 * x,
        };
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

/// Persistent per-row height estimate cache for settled rows (`i < settled_rows`), keyed by the
/// epoch-free style/geometry digest `ver_no_epoch`. Uncomputed sparse slots hold `f32::NAN` so
/// out-of-order lookups never confuse an uninitialized gap with a legitimate `0.0` row height.
#[derive(Default)]
struct TableEstCache {
    ver_no_epoch: (u64, u64),
    values: Vec<f32>,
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
    /// Shared cache of estimated heights for settled rows (`0..settled_rows`).
    est_cache: Rc<RefCell<TableEstCache>>,
    /// Per-snapshot cached `(ver_no_epoch, height)` for the sole unsettled trailing open row
    /// (`i == len - 1` when `settled_rows < len`), kept outside `est_cache` so an older snapshot
    /// retained across a frame or sharing `slot_key` can never observe a newer snapshot's tail.
    open_est: Cell<((u64, u64), f32)>,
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
    next_epoch: u64,
}

impl TableMirrorCache {
    fn new() -> Self {
        Self { tables: Budget::per_runtime_with_gauge(MIRROR_CACHE_BYTES, &super::super::cache::MARKDOWN_GAUGE), next_epoch: 1 }
    }

    fn alloc_epoch(&mut self) -> u64 {
        let e = self.next_epoch;
        self.next_epoch = e.wrapping_add(1).max(1);
        e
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

    let verifying = cfg!(debug_assertions) && rune::memo::is_verifying();
    let cache = slot_key.map(|_| mirror_cache_slot());
    let prev = slot_key.and_then(|k| {
        let c = cache.as_ref()?;
        if verifying { c.borrow().tables.peek(&k).cloned() } else { c.borrow_mut().tables.get(&k).cloned() }
    });

    // Fast path 1: O(1) exact hit on unchanged table.
    if let Some(p) = &prev
        && p.head_digest == head_digest
        && p.len == t.rows.len()
        && p.open == t.open && p.settled_rows == settled_rows
        && p.content_digest == content_digest
    {
        return Rc::clone(p);
    }
    let next_epoch = |fb: u64| cache.as_ref().map_or(fb, |c| if verifying { c.borrow().next_epoch } else { c.borrow_mut().alloc_epoch() });

    // Fast path 2: O(delta) prefix-invariant streaming append / open-tail continuation.
    type ReusedMirror = (
        usize,
        u64,
        u64,
        Vec<(Rc<[Rc<MirroredRow>]>, usize)>,
        Vec<Rc<MirroredRow>>,
        usize,
        Rc<RefCell<TableEstCache>>,
    );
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
        let prefix_epoch = if t.rows.len() >= p.len { p.prefix_epoch } else { next_epoch(p.prefix_epoch.wrapping_add(1)) };
        let est_epoch = if full_prev_unchanged { p.est_epoch } else { next_epoch(p.est_epoch.wrapping_add(1)) };
        let est_cache = if settled_rows >= p.settled_rows {
            // `est_cache` holds only settled indices `< m.settled_rows`; monotonic `settled_rows`
            // plus a verified `0..p.settled_rows` prefix guarantees every snapshot sharing this
            // `Rc` agrees on every slot it can read or write without copying or poisoning `prev`.
            Rc::clone(&p.est_cache)
        } else {
            let old = p.est_cache.borrow();
            let keep = settled_rows.min(old.values.len());
            Rc::new(RefCell::new(TableEstCache {
                ver_no_epoch: old.ver_no_epoch,
                values: old.values[..keep].to_vec(),
            }))
        };
        reused = Some((kept_chunk_rows + tail.len(), prefix_epoch, est_epoch, chunks, tail, bytes, est_cache));
    }

    let (start_idx, prefix_epoch, est_epoch, mut chunks, mut tail, mut heap_bytes, est_cache) = match reused {
        Some(r) => r,
        None => {
            let (pe, ee) = match &prev {
                Some(p) => (next_epoch(p.prefix_epoch.wrapping_add(1)), next_epoch(p.est_epoch.wrapping_add(1))),
                None => { let e = next_epoch(1); (e, e) }
            };
            (
                0,
                pe,
                ee,
                Vec::with_capacity(t.rows.len() / MIRROR_CHUNK),
                Vec::with_capacity(MIRROR_CHUNK),
                128,
                Rc::new(RefCell::new(TableEstCache::default())),
            )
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

    heap_bytes += est_cache.borrow().values.len() * std::mem::size_of::<f32>();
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
        est_cache,
        open_est: Cell::new(((0, 0), f32::NAN)),
        heap_bytes,
    });
    if !verifying && let (Some(k), Some(cache)) = (slot_key, cache) {
        cache.borrow_mut().tables.insert(k, Rc::clone(&mirrored), mirrored.heap_bytes);
    }
    mirrored
}

/// Style- and geometry-only estimate digest (independent of `est_epoch`), covering every
/// non-row-content input read by [`estimate_table_row_height`] so [`TableEstCache`] survives pure
/// streaming appends and open-tail growth while invalidating immediately on style or width changes.
fn style_estimates_version(
    cfg: &Markdown,
    style: &MarkdownStyle,
    card: bool,
    widths: &[f32],
    natural: &[f32],
    opt_digest: u64,
) -> (u64, u64) {
    let mut h = memo::PairHasher::new();
    let font = style.table_font.unwrap_or(style.body);
    (
        card,
        style.table_body.is_some(),
        cfg.wrap_anywhere,
        cfg.word_break,
        style.table_flush_left,
        style.table_shrink,
        style.table_bleed,
        opt_digest,
        style.table_pad.map(f32::to_bits),
        font.size.to_bits(),
        font.line_px().to_bits(),
    )
        .hash(&mut h);
    widths.len().hash(&mut h);
    for &w in widths {
        w.to_bits().hash(&mut h);
    }
    natural.len().hash(&mut h);
    for &w in natural {
        w.to_bits().hash(&mut h);
    }
    h.finish128()
}

struct WindowedTable {
    cfg: Markdown,
    style: MarkdownStyle,
    table: Rc<MirroredTable>,
    geom: Geometry,
    est_widths: Option<Box<[f32]>>,
    est_style_ver: (u64, u64),
    flow: Flow,
    doc_id: Option<u64>,
    fence_doc: Option<u64>,
    block_idx: usize,
    block_key: Rc<str>,
    tail_para_closed: bool,
    settled_greedy_tail: bool,
    card: bool,
    math: WindowMathScope,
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
        math: WindowMathScope,
    ) -> Self {
        let block_idx = r.current_top_block.get();
        let slot_key = (rune::current_runtime_id() != 0).then(|| {
            let mut h = memo::PairHasher::new();
            (r.doc_id.or(r.fence_doc), block_idx, top_level, r.active_table_filter_hash()).hash(&mut h);
            h.finish128()
        });
        let table = sync_mirrored_table(slot_key, t, pre_block, pre, row_maps, r.streaming);
        let est_widths = if geom.fixed.is_some() || r.scroll_wide {
            None
        } else {
            r.s.text_width.or(r.s.prose_width).map(|w| {
                let col_w = if top_level { w } else { r.s.nested_wide_column_width(w) };
                let avail = (col_w - r.flow.get().inset - 2.0 * geom.inset).max(0.0);
                auto_layout(&geom.cols.natural, &geom.cols.min, avail, r.s.table_full_width, r.s.table_shrink)
                    .into_boxed_slice()
            })
        };
        let widths = geom.widths().or(est_widths.as_deref()).unwrap_or(&geom.cols.natural);
        let est_style_ver = style_estimates_version(r.cfg, r.s, card, widths, &geom.cols.natural, geom.row_digest());
        Self {
            cfg: r.cfg.clone_for_virtual(),
            style: r.s.clone(),
            table,
            geom: geom.clone(),
            est_widths,
            est_style_ver,
            flow: r.flow.get(),
            doc_id: r.doc_id,
            fence_doc: r.fence_doc,
            block_idx,
            block_key: r.current_block_key.borrow().clone(),
            tail_para_closed: r.tail_para_closed,
            settled_greedy_tail: r.settled_greedy_tail,
            card,
            math,
        }
    }

    fn renderer(&self) -> Renderer<'_> {
        let mut r = self.cfg.renderer(&self.style, empty_sources(), empty_tasks());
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
        (self.est_style_ver, self.table.est_epoch).hash(&mut h);
        h.finish128()
    }

    fn estimate_row(&self, i: usize) -> Option<f32> {
        let row = self.table.row(i)?;
        let settled = i < self.table.settled_rows;
        if settled {
            let cache = self.table.est_cache.borrow();
            if cache.ver_no_epoch == self.est_style_ver
                && let Some(&cached) = cache.values.get(i)
                && !cached.is_nan()
            {
                return Some(cached);
            }
        } else {
            // `settled_rows` is `len` or `len - 1`, so only `i == len - 1` can be unsettled.
            let (ver, cached) = self.table.open_est.get();
            if ver == self.est_style_ver && !cached.is_nan() {
                return Some(cached);
            }
        }
        #[cfg(test)]
        ESTIMATE_COMPUTES.set(ESTIMATE_COMPUTES.get() + 1);
        let h = estimate_table_row_height_padded(
            &row.cells,
            self.estimate_widths(),
            &self.geom.cols.natural,
            &self.style,
            self.cfg.wrap_anywhere,
            i > 0,
            0.0,
            self.geom.optimal.as_deref(),
        );
        if settled {
            let mut cache = self.table.est_cache.borrow_mut();
            if cache.ver_no_epoch != self.est_style_ver {
                cache.values.clear();
                cache.ver_no_epoch = self.est_style_ver;
            }
            if cache.values.len() <= i {
                cache.values.resize(i + 1, f32::NAN);
            }
            cache.values[i] = h;
        } else {
            self.table.open_est.set((self.est_style_ver, h));
        }
        Some(h)
    }

    fn build_row(&self, i: usize) -> El {
        let Some(row_data) = self.table.row(i) else {
            return el().w_full();
        };
        let r = self.renderer();
        self.math.run(|| memo::with_renderer(&r, || {
            let outline_clipped =
                !self.card && self.geom.ring.is_some() && r.s.table_frame.is_none() && self.geom.fixed.is_none();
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
                    outline_clipped,
                );
            if self.card {
                row
            } else {
                col().w_full().child(r.table_rule(Some(i), false)).child(row)
            }
        }))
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
        let (math_scope, math_ver) = WindowMathScope::capture(table_has_math(t, pre_block));
        let snap = Rc::new(WindowedTable::new(self, t, pre_block, pre, row_maps, geom, top_level, card, math_scope));
        let prefix_ver = (self.doc_id, table_block_idx, card, self.active_table_filter_hash(), snap.table.prefix_epoch, math_ver, self.word_break);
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
            .virtual_initial_quiet_prefix(if self.streaming { WINDOW_TABLE_MIN_ROWS.min(row_count) } else { 0 })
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
    use std::fmt::Write as _;

    use super::super::measure::Columns;
    use super::*;

    fn parse_table(src: &str, streaming: bool) -> (Table, Rc<memo::PreBlock>, Vec<Vec<SpanMap>>) {
        let (blocks, _, _, _, _, maps) =
            if streaming { parse_streaming_with(src, Dialect::default()) } else { parse_doc(src, false) };
        let pre = memo::precompute_block(&blocks[0], maps.first());
        let rows = match &maps[0] {
            BlockMap::Table(tm) => tm.rows.clone(),
            _ => Vec::new(),
        };
        let table = match blocks.into_iter().next().unwrap() {
            Block::Table(t) => t,
            _ => panic!("expected table"),
        };
        (table, pre, rows)
    }

    fn make_rows(rows: usize, open_tail: Option<&str>) -> String {
        let mut s = String::from("| Key | Value | Score |\n| --- | --- | --- |\n");
        for i in 0..rows {
            writeln!(s, "| row-{i} | val-{i} | {i} |").unwrap();
        }
        if let Some(tail) = open_tail {
            s.push_str(tail);
        }
        s
    }

    fn fixed_geom(widths: &[f32], natural: &[f32]) -> Geometry {
        Geometry {
            cols: Rc::new(Columns { natural: natural.to_vec(), min: vec![20.0; natural.len()], fit: natural.to_vec() }),
            total: widths.iter().sum(),
            center: false,
            nudge: 0.0,
            ring: None,
            fill: None,
            inset: 0.0,
            fixed: Some((widths.to_vec(), false)),
            dir: None,
            optimal: None,
        }
    }

    fn make_windowed(cfg: Markdown, style: MarkdownStyle, table: Rc<MirroredTable>, geom: Geometry) -> WindowedTable {
        let card = style.table_body.is_some();
        let est_style_ver =
            style_estimates_version(&cfg, &style, card, geom.widths().unwrap_or(&geom.cols.natural), &geom.cols.natural, geom.row_digest());
        WindowedTable {
            cfg,
            style,
            table,
            geom,
            est_widths: None,
            est_style_ver,
            flow: Flow::default(),
            doc_id: None,
            fence_doc: None,
            block_idx: 0,
            block_key: Rc::from("b0"),
            tail_para_closed: false,
            settled_greedy_tail: false,
            card,
            math: WindowMathScope::default(),
        }
    }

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

    #[test]
    fn est_cache_streaming_append_open_tail_and_isolation() {
        let slot = Some((0x7AB1_E001, 0x7AB1_E002));
        let style = MarkdownStyle::neutral(true).table_full_width(true);
        let geom = fixed_geom(&[80.0, 90.0, 50.0], &[80.0, 400.0, 50.0]);
        let widths = geom.widths().unwrap();

        // 1. Seed 40 settled rows and populate cache; out-of-bounds returns None without growing.
        let src40 = make_rows(40, None);
        let (t40, p40, m40_maps) = parse_table(&src40, true);
        let mir40 = sync_mirrored_table(slot, &t40, Some(&p40), p40.table(), &m40_maps, true);
        let wt40 = make_windowed(Markdown::new(&src40), style.clone(), Rc::clone(&mir40), geom.clone());
        reset_estimate_computes();
        for i in 0..40 {
            let want = estimate_table_row_height(&t40.rows[i], widths, &geom.cols.natural, &style, false, i > 0, 0.0);
            assert_eq!(wt40.estimate_row(i).unwrap().to_bits(), want.to_bits());
        }
        assert_eq!(estimate_computes(), 40);
        assert!(wt40.estimate_row(40).is_none());
        assert_eq!(mir40.est_cache.borrow().values.len(), 40);

        // 2. Append 20 settled rows (40 -> 60): shares est_cache, recomputes only 40..60.
        let src60 = make_rows(60, None);
        let (t60, p60, m60_maps) = parse_table(&src60, true);
        let mir60 = sync_mirrored_table(slot, &t60, Some(&p60), p60.table(), &m60_maps, true);
        assert!(Rc::ptr_eq(&mir40.est_cache, &mir60.est_cache));
        assert!(mir60.heap_bytes >= 40 * std::mem::size_of::<f32>());
        let wt60 = make_windowed(Markdown::new(&src60), style.clone(), Rc::clone(&mir60), geom.clone());
        assert_eq!(wt40.estimates_version(), wt60.estimates_version());
        reset_estimate_computes();
        for i in 0..60 {
            let want = estimate_table_row_height(&t60.rows[i], widths, &geom.cols.natural, &style, false, i > 0, 0.0);
            assert_eq!(wt60.estimate_row(i).unwrap().to_bits(), want.to_bits());
        }
        assert_eq!(estimate_computes(), 20);

        // 3. Grow open trailing row 60 across two live snapshots: 0..60 hit est_cache and open rows
        //    stay isolated in per-snapshot `open_est` without poisoning the older snapshot.
        let open_short = make_rows(60, Some("| row-60 | short | 60 |"));
        let (ts, ps, ms_maps) = parse_table(&open_short, true);
        assert_eq!(ts.rows.len(), 61);
        assert!(ts.open);
        let mir_s = sync_mirrored_table(slot, &ts, Some(&ps), ps.table(), &ms_maps, true);
        assert!(Rc::ptr_eq(&mir60.est_cache, &mir_s.est_cache));
        let wt_s = make_windowed(Markdown::new(&open_short), style.clone(), Rc::clone(&mir_s), geom.clone());

        let long_cell = "one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen";
        let open_long = make_rows(60, Some(&format!("| row-60 | {long_cell} | 60 |")));
        let (tl, pl, ml_maps) = parse_table(&open_long, true);
        assert!(tl.open);
        let mir_l = sync_mirrored_table(slot, &tl, Some(&pl), pl.table(), &ml_maps, true);
        assert!(Rc::ptr_eq(&mir_s.est_cache, &mir_l.est_cache));
        let wt_l = make_windowed(Markdown::new(&open_long), style.clone(), Rc::clone(&mir_l), geom.clone());
        assert_ne!(wt_s.estimates_version(), wt_l.estimates_version());

        reset_estimate_computes();
        for i in 0..61 {
            let want = estimate_table_row_height(&tl.rows[i], widths, &geom.cols.natural, &style, false, i > 0, 0.0);
            assert_eq!(wt_l.estimate_row(i).unwrap().to_bits(), want.to_bits());
        }
        assert_eq!(estimate_computes(), 1);
        assert_eq!(wt_l.estimate_row(60), wt_l.estimate_row(60));
        assert_eq!(estimate_computes(), 1);

        let want_short = estimate_table_row_height(&ts.rows[60], widths, &geom.cols.natural, &style, false, true, 0.0);
        let want_long = estimate_table_row_height(&tl.rows[60], widths, &geom.cols.natural, &style, false, true, 0.0);
        assert!(want_long > want_short);
        assert_eq!(wt_s.estimate_row(60).unwrap().to_bits(), want_short.to_bits());
        assert_eq!(wt_l.estimate_row(60).unwrap().to_bits(), want_long.to_bits());

        // 4. Shrinking `settled_rows` (closed -> open trailing row on identical cells) forks
        //    `est_cache` truncated to `settled_rows` so neither snapshot sees stale row 59.
        let slot2 = Some((0x7AB1_E003, 0x7AB1_E004));
        let mir_c = sync_mirrored_table(slot2, &t60, Some(&p60), p60.table(), &m60_maps, true);
        let wt_c = make_windowed(Markdown::new(&src60), style.clone(), Rc::clone(&mir_c), geom.clone());
        let want_c59 = estimate_table_row_height(&t60.rows[59], widths, &geom.cols.natural, &style, false, true, 0.0);
        assert_eq!(wt_c.estimate_row(59).unwrap().to_bits(), want_c59.to_bits());

        let src60_open = src60.trim_end_matches('\n');
        let (to, po, mo_maps) = parse_table(src60_open, false);
        assert!(to.open && !t60.open);
        let mir_o = sync_mirrored_table(slot2, &to, Some(&po), po.table(), &mo_maps, true);
        assert!(!Rc::ptr_eq(&mir_c.est_cache, &mir_o.est_cache));
        assert_eq!(mir_o.est_cache.borrow().values.len(), 59);

        let closed_long = make_rows(59, Some(&format!("| row-59 | {long_cell} | 59 |\n")));
        let (tcl, pcl, mcl_maps) = parse_table(&closed_long, true);
        let mir_cl = sync_mirrored_table(slot2, &tcl, Some(&pcl), pcl.table(), &mcl_maps, true);
        let wt_cl = make_windowed(Markdown::new(&closed_long), style.clone(), Rc::clone(&mir_cl), geom.clone());
        let want_cl59 = estimate_table_row_height(&tcl.rows[59], widths, &geom.cols.natural, &style, false, true, 0.0);
        assert!(want_cl59 > want_c59);
        assert_eq!(wt_cl.estimate_row(59).unwrap().to_bits(), want_cl59.to_bits());
        assert_eq!(wt_c.estimate_row(59).unwrap().to_bits(), want_c59.to_bits());

        // 5. Prefix edit replaces `est_cache` and returns the updated row height.
        let edited = src60.replacen("| row-10 | val-10 | 10 |", &format!("| row-10 | {long_cell} | 10 |"), 1);
        let (te, pe, me_maps) = parse_table(&edited, true);
        let mir_e = sync_mirrored_table(slot2, &te, Some(&pe), pe.table(), &me_maps, true);
        assert!(!Rc::ptr_eq(&mir_cl.est_cache, &mir_e.est_cache));
        let wt_e = make_windowed(Markdown::new(&edited), style.clone(), mir_e, geom.clone());
        let want_e = estimate_table_row_height(&te.rows[10], widths, &geom.cols.natural, &style, false, true, 0.0);
        assert_eq!(wt_e.estimate_row(10).unwrap().to_bits(), want_e.to_bits());
        mirror_cache_slot().borrow_mut().tables.rest();
    }

    #[test]
    fn est_cache_out_of_order_uses_nan_sentinel_and_caches_zero_height() {
        let src = make_rows(60, None);
        let (t, pre, maps) = parse_table(&src, false);
        let mir = sync_mirrored_table(None, &t, Some(&pre), pre.table(), &maps, false);
        let style = MarkdownStyle::neutral(true).table_full_width(true);
        let geom = fixed_geom(&[80.0, 90.0, 50.0], &[80.0, 400.0, 50.0]);
        let wt = make_windowed(Markdown::new(&src), style.clone(), Rc::clone(&mir), geom.clone());
        let widths = geom.widths().unwrap();

        reset_estimate_computes();
        let want50 = estimate_table_row_height(&t.rows[50], widths, &geom.cols.natural, &style, false, true, 0.0);
        assert_eq!(wt.estimate_row(50).unwrap().to_bits(), want50.to_bits());
        assert_eq!(estimate_computes(), 1);
        {
            let cache = mir.est_cache.borrow();
            assert_eq!(cache.values.len(), 51);
            assert!(cache.values[10].is_nan());
            assert!(!cache.values[50].is_nan());
        }
        let want10 = estimate_table_row_height(&t.rows[10], widths, &geom.cols.natural, &style, false, true, 0.0);
        assert!(want10 > 0.0);
        assert_eq!(wt.estimate_row(10).unwrap().to_bits(), want10.to_bits());
        assert_eq!(estimate_computes(), 2);
        assert_eq!(wt.estimate_row(10).unwrap().to_bits(), want10.to_bits());
        assert_eq!(estimate_computes(), 2);

        // A legitimate `0.0` height (card row 0, zero padding, zero font size) is cached as a hit.
        let kit = Kit::neutral(true);
        let zero_font = TextStyle { size: 0.0, line_height: 0.0, ..style.body };
        let zero_style =
            MarkdownStyle::from_kit(&kit).table_card(&kit).table_font(zero_font).table_cell_padding(0.0, 0.0);
        let wt_zero = make_windowed(Markdown::new(&src), zero_style, mir, geom);
        reset_estimate_computes();
        assert_eq!(wt_zero.estimate_row(0), Some(0.0));
        assert_eq!(wt_zero.estimate_row(0), Some(0.0));
        assert_eq!(estimate_computes(), 1);
    }

    #[test]
    fn est_cache_invalidates_on_style_or_width_change_and_shares_renderer_vecs() {
        let mut src = make_rows(4, None);
        src.push_str("| row-4 | superlongunbreakabletoken and wrapping words | 4 |\n");
        let (t, pre, maps) = parse_table(&src, false);
        let mir = sync_mirrored_table(None, &t, Some(&pre), pre.table(), &maps, false);
        let base_style = MarkdownStyle::neutral(true).table_cell_padding(6.0, 4.0);
        let base_geom = fixed_geom(&[80.0, 60.0, 50.0], &[80.0, 400.0, 50.0]);

        let wt0 = make_windowed(Markdown::new(&src), base_style.clone(), Rc::clone(&mir), base_geom.clone());
        let r1 = wt0.renderer();
        let r2 = wt0.renderer();
        assert!(Rc::ptr_eq(&r1.sources, &r2.sources));
        assert!(Rc::ptr_eq(&r1.tasks, &r2.tasks));
        assert!(r1.sources.is_empty() && r1.tasks.is_empty());

        let kit = Kit::neutral(true);
        let bigger_font = TextStyle { size: base_style.body.size + 4.0, line_height: 0.0, ..base_style.body };
        let taller_line = TextStyle { line_height: base_style.body.line_px() + 6.0, ..base_style.body };
        let variants = [
            (Markdown::new(&src), base_style.clone().table_cell_padding(6.0, 12.0), base_geom.clone()),
            (Markdown::new(&src), base_style.clone().table_font(bigger_font), base_geom.clone()),
            (Markdown::new(&src), base_style.clone().table_font(taller_line), base_geom.clone()),
            (Markdown::new(&src), base_style.clone().table_flush_left(true), base_geom.clone()),
            (Markdown::new(&src), base_style.clone().table_card(&kit), base_geom.clone()),
            (Markdown::new(&src).wrap_anywhere(true), base_style.clone(), base_geom.clone()),
            (Markdown::new(&src), base_style.clone(), fixed_geom(&[80.0, 30.0, 50.0], &[80.0, 400.0, 50.0])),
            (Markdown::new(&src), base_style.clone(), fixed_geom(&[80.0, 60.0, 50.0], &[80.0, 40.0, 50.0])),
        ];

        for (cfg, st, g) in variants {
            assert!(wt0.estimate_row(1).is_some());
            assert!(wt0.estimate_row(4).is_some());
            let wrap = cfg.wrap_anywhere;
            let wv = make_windowed(cfg, st.clone(), Rc::clone(&mir), g.clone());
            assert_ne!(wv.est_style_ver, wt0.est_style_ver);
            let widths = g.widths().unwrap();
            reset_estimate_computes();
            let want4 = estimate_table_row_height(&t.rows[4], widths, &g.cols.natural, &st, wrap, true, 0.0);
            assert_eq!(wv.estimate_row(4).unwrap().to_bits(), want4.to_bits());
            assert!(mir.est_cache.borrow().values[1].is_nan());
            let want1 = estimate_table_row_height(&t.rows[1], widths, &g.cols.natural, &st, wrap, true, 0.0);
            assert_eq!(wv.estimate_row(1).unwrap().to_bits(), want1.to_bits());
            assert_eq!(estimate_computes(), 2);
        }
    }

    #[test]
    fn mirror_cache_eviction_does_not_reuse_stale_epochs_and_refreshes_settled_rows() {
        let slot = Some((0x7AB1_E0F8, 0x7AB1_E0F9));
        let style = MarkdownStyle::neutral(true).table_full_width(true);
        let geom = fixed_geom(&[80.0, 90.0, 50.0], &[80.0, 400.0, 50.0]);
        let long_cell = "one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen";

        let src1 = make_rows(40, None);
        let (t1, p1, m1) = parse_table(&src1, false);
        let mir1 = sync_mirrored_table(slot, &t1, Some(&p1), p1.table(), &m1, false);
        let wt1 = make_windowed(Markdown::new(&src1), style.clone(), Rc::clone(&mir1), geom.clone());

        // Evict the entry (as `rest` / `trim_unused` / budget cap does), then edit a row in place
        // with identical row count and column widths: epochs must advance past `mir1`.
        mirror_cache_slot().borrow_mut().tables.rest();
        let src2 = src1.replacen("| row-35 | val-35 | 35 |", &format!("| row-35 | {long_cell} | 35 |"), 1);
        let (t2, p2, m2) = parse_table(&src2, false);
        let mir2 = sync_mirrored_table(slot, &t2, Some(&p2), p2.table(), &m2, false);
        let wt2 = make_windowed(Markdown::new(&src2), style.clone(), Rc::clone(&mir2), geom.clone());
        assert_ne!(mir2.prefix_epoch, mir1.prefix_epoch);
        assert_ne!(mir2.est_epoch, mir1.est_epoch);
        assert_ne!(wt2.estimates_version(), wt1.estimates_version());

        // Bump in place once more, evict again, and confirm no collision with either prior epoch.
        let src3 = src2.replacen("| row-12 | val-12 | 12 |", &format!("| row-12 | {long_cell} | 12 |"), 1);
        let (t3, p3, m3) = parse_table(&src3, false);
        let mir3 = sync_mirrored_table(slot, &t3, Some(&p3), p3.table(), &m3, false);
        mirror_cache_slot().borrow_mut().tables.rest();
        let mir4 = sync_mirrored_table(slot, &t1, Some(&p1), p1.table(), &m1, false);
        for prior in [&mir1, &mir2, &mir3] {
            assert_ne!(mir4.prefix_epoch, prior.prefix_epoch);
            assert_ne!(mir4.est_epoch, prior.est_epoch);
        }

        // Flipping `streaming: true -> false` on an open table refreshes `settled_rows` without
        // bumping epochs or dropping the shared `est_cache`.
        let open_src = make_rows(39, Some("| row-39 | tail | 39 |"));
        let (to, po, mo) = parse_table(&open_src, true);
        assert!(to.open && to.rows.len() == 40);
        let mir_open = sync_mirrored_table(slot, &to, Some(&po), po.table(), &mo, true);
        assert_eq!(mir_open.settled_rows, 39);
        let mir_done = sync_mirrored_table(slot, &to, Some(&po), po.table(), &mo, false);
        assert_eq!(mir_done.settled_rows, 40);
        assert_eq!(mir_done.prefix_epoch, mir_open.prefix_epoch);
        assert_eq!(mir_done.est_epoch, mir_open.est_epoch);
        assert!(Rc::ptr_eq(&mir_open.est_cache, &mir_done.est_cache));
        mirror_cache_slot().borrow_mut().tables.rest();
    }
}
