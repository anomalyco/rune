//! Blocks to elements: block keys and margins, code and diff blocks, lists, quotes, tables and
//! diagrams.

use super::*;

mod blocks;
mod chunks;
mod code;
mod hyphens;
mod inline;
mod source_copy;

pub(crate) use blocks::WINDOW_BLOCKS_MIN;
pub(in crate::markdown) use blocks::{ProseCap, math as window_math};
#[cfg(test)]
pub(in crate::markdown) use blocks::{estimate_top_block_height, style_estimates_digest};
pub(super) use chunks::{ChunkIndex, GROUP_BLOCKS, LEAF_SIZE};
#[cfg(test)]
pub(super) use chunks::{memo_lookups, reset_memo_lookups};
pub(super) use code::{VerifiedCodeStream, VerifiedStream, code_overflows};
#[cfg(test)]
pub(super) use code::{diff_line_builds, reset_diff_line_builds};
pub(super) use hyphens::apply_inline_code_hyphens;
pub(super) use inline::{clear_streamed_greedy_doc, doc_tail_para_closed, greedy_doc_id, has_streamed_greedy_doc};
#[cfg(test)]
pub(super) use inline::{ParaJustify, atoms as atoms_of, capture_para_justifies, tail_para_closed};
pub(super) use source_copy::source_copy;

/// How inline code's two `U+202F` padding spaces (`PAD`) reach `pad` points per side without
/// ever exceeding `font.size` (which would inflate the line box and drop the baseline below a
/// list marker).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PadStyle {
    pub(super) size: Option<f32>,
    pub(super) letter_spacing: Option<f32>,
}

/// 4-slot per-[`Renderer`] cache of settled [`PadStyle`] values keyed by `(font, MetricsKey)`.
/// Backed by [`Cell`] (no `thread_local!`, `!Sync` matching [`Renderer`]).
#[derive(Default)]
pub(super) struct PadCache {
    pub(super) slots: [Cell<Option<(TextStyle, crate::MetricsKey, PadStyle)>>; 4],
    next: Cell<u8>,
}

impl PadCache {
    #[inline]
    pub(super) fn get(&self, font: TextStyle, key: crate::MetricsKey) -> Option<PadStyle> {
        for slot in &self.slots {
            if let Some((f, mk, ps)) = slot.get() && mk == key && f == font {
                return Some(ps);
            }
        }
        None
    }

    pub(super) fn insert(&self, font: TextStyle, key: crate::MetricsKey, style: PadStyle) {
        let idx = self
            .slots
            .iter()
            .position(|s| s.get().is_none_or(|(_, mk, _)| mk != key))
            .unwrap_or_else(|| {
                let i = usize::from(self.next.get()) & 3;
                self.next.set((i as u8 + 1) & 3);
                i
            });
        self.slots[idx].set(Some((font, key, style)));
    }
}

pub(super) struct Renderer<'a> {
    /// The document being drawn: every wire, flag, highlighter and cached map on [`Markdown`].
    pub(super) cfg: &'a Markdown,
    /// Whether the document's single trailing `open_tail` paragraph has already been closed by a
    /// blank line in the source, evaluated once while `src` is borrowed so `'static` virtual
    /// closures never need to retain or copy the document string.
    pub(super) tail_para_closed: bool,
    /// The resolved style, borrowed for this draw instead of cloned into every renderer.
    pub(super) s: &'a MarkdownStyle,
    pub(super) sources: Rc<Vec<Source>>,
    /// Document-wide index of `sources[0]` (0 for full-document renders; non-zero for isolated
    /// windowed block builds).
    pub(super) source_base: usize,
    /// The next of `sources`, advanced at each [`Block::Code`] in document order.
    pub(super) next_source: Cell<usize>,
    /// The next diff fence index, advanced at each [`Block::Diff`] in document order.
    pub(super) next_diff: Cell<usize>,
    pub(super) tasks: Rc<Vec<Option<(TaskState, usize)>>>,
    /// Document-wide index of `tasks[0]` (0 for full-document renders; non-zero for isolated
    /// windowed block builds).
    pub(super) task_base: usize,
    /// The next of `tasks`, advanced at each list item in document order.
    pub(super) next_task: Cell<usize>,
    /// Written ordered-list item numbers indexed by document-wide `task_idx`, populated only when
    /// [`Markdown::preserve_list_numbers`] is enabled and an ordered list is present.
    pub(super) list_numbers: Option<Rc<Vec<Option<u64>>>>,
    pub(super) current_block_key: RefCell<Rc<str>>,
    /// Current top-level block index being rendered (used to key streaming tail paragraphs).
    pub(super) current_top_block: Cell<usize>,
    /// Stable per-document identity key for live runtime builds (never derived from raw source text alone).
    pub(super) doc_id: Option<u64>,
    /// What this draw's streaming Mermaid fences are held by between frames: [`Self::doc_id`], or
    /// the unkeyed document's occurrence in the mounted view's memo scope and virtual row.
    pub(super) fence_doc: Option<u64>,
    /// Verified append-only stream epoch identity when [`Markdown::stream_key`] matches `src.len()`
    /// and no [`InputTransform`] is active (used to skip full-prefix re-hashing in overflow checks).
    pub(super) verified_stream: Option<VerifiedStream>,
    /// `Markdown::code_frame`, `Markdown::code_wrap` and `Markdown::wrap_code`, resolved once.
    pub(super) code_frame: Option<CodeWire>,
    /// Next table ordinal inside the current top-level block (reset on each top-level block).
    pub(super) block_tables: Cell<usize>,
    /// Optional table frame, header-cell, collapse, and column-hiding hooks resolved once.
    pub(super) table_wire: Option<super::frames::TableWire>,
    /// Metadata for the table currently being built when `table_wire` is active.
    pub(super) active_table: RefCell<Option<Rc<table::ActiveTable>>>,
    /// `Markdown::trailing_on_last_line`, taken once when rendering the top-level document.
    pub(super) trailing_last_line: RefCell<Option<(f32, El)>>,
    /// Where the blocks being drawn sit: list depth and a quote's text colour.
    pub(super) flow: Cell<Flow>,
    /// Whether this non-streaming render settles a document whose trailing paragraph was already
    /// laid out under `ParaJustify::Greedy` while streaming in this runtime.
    pub(super) settled_greedy_tail: bool,
    /// Whether nested `rune::memo::cached` entries are reachable across frames (false for
    /// non-windowed, non-stable documents already wrapped in the outer whole-document digest memo).
    pub(super) allow_inner_memo: bool,
    /// 4-slot per-draw cache of settled inline-code [`PadStyle`] keyed by `(font, MetricsKey)`.
    pub(super) pad_cache: PadCache,
    /// 2-slot per-draw cache of settled table single-code-cell span templates (header and body).
    pub(super) code_cell_tpl: table::CodeCellTplCache,
}

/// A renderer reads every wire, flag and highlighter straight off the document it draws, so
/// `r.on_link` and `r.wrap_anywhere` mean [`Markdown::on_link`] and [`Markdown::wrap_anywhere`];
/// only per-draw state (source/task cursors, flow, the taken trailing line) lives here.
impl Renderer<'_> {
    #[inline]
    pub(super) fn source_at(&self, n: usize) -> Option<&Source> {
        self.sources.get(n.checked_sub(self.source_base)?)
    }

    #[inline]
    pub(super) fn task_at(&self, n: usize) -> Option<Option<(TaskState, usize)>> {
        self.tasks.get(n.checked_sub(self.task_base)?).copied()
    }

    #[inline]
    pub(super) fn list_item_number(&self, start: Option<u64>, k: usize, task_idx: usize) -> Option<u64> {
        let base = start?;
        if let Some(nums) = &self.list_numbers
            && let Some(Some(written)) = nums.get(task_idx)
        {
            return Some(*written);
        }
        Some(base.saturating_add(k as u64))
    }

    #[inline]
    pub(super) fn sources_slice(&self, at: usize, len: usize) -> Option<&[Source]> {
        let rel = at.checked_sub(self.source_base)?;
        self.sources.get(rel..rel.checked_add(len)?)
    }

    #[inline]
    pub(super) fn tasks_slice(&self, at: usize, len: usize) -> Option<&[Option<(TaskState, usize)>]> {
        let rel = at.checked_sub(self.task_base)?;
        self.tasks.get(rel..rel.checked_add(len)?)
    }
}

impl std::ops::Deref for Renderer<'_> {
    type Target = Markdown;

    fn deref(&self) -> &Markdown {
        self.cfg
    }
}

/// What the blocks being drawn sit in.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Flow {
    /// Lists around them (0 at the top level).
    pub(super) lists: u32,
    /// A block quote's text colour, when they're in one.
    pub(super) ink: Option<Color>,
    /// Whether they're in a block quote.
    pub(super) quoted: bool,
    /// The alert kind of the innermost enclosing block quote, or `None` for a plain quote or outside one.
    pub(super) alert: Option<AlertKind>,
    /// How much narrower than the text column they are: list indents and quote rules.
    pub(super) inset: f32,
    /// The columns a nested list's copied markers are indented by (`"  - "` under `"- "`).
    pub(super) cols: usize,
    /// The marker a copy puts before the paragraph that opens a list item, its indent, and the
    /// newlines before it: two to set a top-level list apart from the block before it.
    pub(super) lead: Option<(usize, Lead, u8)>,
}

/// A list item's marker as copying writes it.
#[derive(Clone, Copy, Debug)]
pub(super) enum Lead {
    Bullet,
    Number(u64),
    Task(TaskState),
}

impl Lead {
    #[cfg(test)]
    pub(super) fn marker(self) -> String {
        self.copy_prefix(0)
    }

    /// Formats `cols` leading spaces followed by this item's marker into a single pre-sized buffer.
    pub(super) fn copy_prefix(self, cols: usize) -> String {
        use std::fmt::Write as _;
        let mut out = String::with_capacity(cols + self.width().max(6));
        out.extend(std::iter::repeat_n(' ', cols));
        match self {
            Lead::Bullet => out.push_str("- "),
            Lead::Number(n) => {
                write!(out, "{n}. ").ok();
            }
            Lead::Task(state) => {
                out.push_str("- ");
                out.push_str(state.marker());
                out.push(' ');
            }
        }
        out
    }

    /// The columns a list nested in the item is indented by, past the item's own.
    pub(super) fn width(self) -> usize {
        match self {
            Lead::Number(n) => n.checked_ilog10().map_or(1, |d| d as usize + 1) + 2,
            _ => 2,
        }
    }
}

/// The keys [`Renderer::blocks`] gives `n` blocks.
pub(super) fn rendered_keys(n: usize, keys: &[String]) -> Vec<String> {
    if keys.is_empty() {
        return (0..n).map(|i| format!("b{i}")).collect();
    }
    let mut remaining: std::collections::HashMap<&str, usize, std::hash::BuildHasherDefault<rune_motion::Fx>> =
        std::collections::HashMap::with_capacity_and_hasher(keys.len(), std::hash::BuildHasherDefault::default());
    for k in keys {
        if !k.is_empty() {
            *remaining.entry(k.as_str()).or_insert(0) += 1;
        }
    }
    let mut used: std::collections::HashSet<std::borrow::Cow<'_, str>, std::hash::BuildHasherDefault<rune_motion::Fx>> =
        std::collections::HashSet::with_capacity_and_hasher(n, std::hash::BuildHasherDefault::default());
    let mut next_n = 0usize;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        if let Some(k) = keys.get(i).map(String::as_str).filter(|k| !k.is_empty()) {
            if let Some(rem) = remaining.get_mut(k) {
                *rem -= 1;
            }
            if used.insert(std::borrow::Cow::Borrowed(k)) {
                out.push(k.to_owned());
                continue;
            }
        }
        let mut cand = format!("b{i}");
        while used.contains(cand.as_str()) || remaining.get(cand.as_str()).is_some_and(|&c| c > 0) {
            cand = format!("b{next_n}");
            next_n += 1;
        }
        used.insert(std::borrow::Cow::Owned(cand.clone()));
        out.push(cand);
    }
    out
}

/// (margin-top, margin-bottom) per block, collapsed like CSS margins.
pub(super) fn margins(b: &Block, s: &MarkdownStyle) -> (f32, f32) {
    match b {
        Block::Para(_) => (s.paragraph_margin[0], s.paragraph_margin[1]),
        Block::Heading(level, _) => {
            let [top, bottom] = s.heading_margin[usize::from((*level).clamp(1, 6) - 1)];
            (top, bottom)
        }
        Block::Code { .. } | Block::Diff(_) | Block::Mermaid(_) => (s.code_margin[0], s.code_margin[1]),
        Block::List { .. } => (s.block_margin[0][0], s.block_margin[0][1]),
        Block::Quote(_) => (s.block_margin[1][0], s.block_margin[1][1]),
        Block::Rule => (s.block_margin[2][0], s.block_margin[2][1]),
        Block::Table(_) => (s.table_margin[0], s.table_margin[1]),
        Block::Image { .. } => (s.image_margin[0], s.image_margin[1]),
    }
}

/// Block `b`'s (margin-top, margin-bottom) as CSS collapses them, `i` its place among its
/// siblings and `in_item` whether they're a list item's: a list item's first paragraph has
/// none, a later one 8 above and 12 below, a nested list 4 each way. A quote or a list has no
/// vertical padding or border, so its first child's top margin and its last child's bottom
/// margin pass through it, and a list item's 8 through the list: a quote that ends a list item
/// spaces the list 16 from what follows, as it would standing alone.
pub(super) fn collapsed(b: &Block, s: &MarkdownStyle, i: usize, in_item: bool) -> (f32, f32) {
    (collapsed_top(b, s, i, in_item), collapsed_bottom(b, s, i, in_item))
}

fn own_margins(b: &Block, s: &MarkdownStyle, i: usize, in_item: bool) -> (f32, f32) {
    match b {
        Block::Para(_) if in_item => (if i == 0 { 0.0 } else { 8.0 }, if i == 0 { 0.0 } else { 12.0 }),
        Block::List { .. } if in_item => (s.list_nested_margin[0], s.list_nested_margin[1]),
        _ => margins(b, s),
    }
}

fn collapsed_top(mut b: &Block, s: &MarkdownStyle, mut i: usize, mut in_item: bool) -> f32 {
    let mut top = 0.0f32;
    loop {
        top = top.max(own_margins(b, s, i, in_item).0);
        match b {
            Block::Quote(inner) => match inner.first() {
                Some(f) => (b, i, in_item) = (f, 0, false),
                None => return top,
            },
            Block::List { items, .. } => match items.first().and_then(|item| item.first()) {
                Some(f) => (b, i, in_item) = (f, 0, true),
                None => return top,
            },
            _ => return top,
        }
    }
}

fn collapsed_bottom(mut b: &Block, s: &MarkdownStyle, mut i: usize, mut in_item: bool) -> f32 {
    let mut bot = 0.0f32;
    loop {
        bot = bot.max(own_margins(b, s, i, in_item).1);
        match b {
            Block::Quote(inner) => match inner.last() {
                Some(l) => (b, i, in_item) = (l, inner.len() - 1, false),
                None => return bot,
            },
            Block::List { items, .. } => match items.last() {
                Some(item) => {
                    bot = bot.max(s.list_gap);
                    match item.last() {
                        Some(l) => (b, i, in_item) = (l, item.len() - 1, true),
                        None => return bot,
                    }
                }
                None => return bot,
            },
            _ => return bot,
        }
    }
}

pub(super) use crate::syntax::hash_of;

type FenceDocCounts = std::collections::HashMap<
    (u64, u64),
    u32,
    std::hash::BuildHasherDefault<rune_motion::Fx>,
>;

#[derive(Default)]
struct UnkeyedFenceDocs {
    pass: u64,
    counts: FenceDocCounts,
    #[cfg(debug_assertions)]
    verify_pass: u64,
    #[cfg(debug_assertions)]
    verify_counts: FenceDocCounts,
}

fn rest_unkeyed_fence_docs(docs: &mut UnkeyedFenceDocs, _commit_gen: u64) {
    docs.counts.clear();
    if docs.counts.capacity() > 32 {
        docs.counts.shrink_to(0);
    }
    #[cfg(debug_assertions)]
    {
        docs.verify_counts.clear();
        if docs.verify_counts.capacity() > 32 {
            docs.verify_counts.shrink_to(0);
        }
    }
}

fn unkeyed_fence_docs_slot() -> Rc<RefCell<UnkeyedFenceDocs>> {
    rune::runtime_slot(UnkeyedFenceDocs::default, Some(rest_unkeyed_fence_docs))
}

/// Claims the `(scope, row, ord)` identity slot for an unkeyed document: the mounted view,
/// virtual row, and per-pass occurrence ordinal it draws at (stable frame to frame), so unkeyed
/// sibling documents never share a `FenceId` without hashing on memo hits. Call
/// [`finish_view_doc_id`] only when a miss or uncached render needs the `u64` digest. Returns
/// `None` outside a live view build, where a drawing could not be held between frames anyway.
#[inline]
pub(super) fn next_view_doc_slot() -> Option<(u64, u64, u32)> {
    if rune::current_runtime_id() == 0 {
        return None;
    }
    let (pass, scope, row) = rune::memo::build_scope_pass()?;
    let slot = unkeyed_fence_docs_slot();
    let mut guard = slot.borrow_mut();
    let docs = &mut *guard;
    #[cfg(debug_assertions)]
    let (cur_pass, counts) = if rune::memo::is_verifying() {
        (&mut docs.verify_pass, &mut docs.verify_counts)
    } else {
        (&mut docs.pass, &mut docs.counts)
    };
    #[cfg(not(debug_assertions))]
    let (cur_pass, counts) = (&mut docs.pass, &mut docs.counts);
    if *cur_pass != pass {
        *cur_pass = pass;
        counts.clear();
        if counts.capacity() > 32 {
            counts.shrink_to(32);
        }
    }
    let ord = *counts
        .entry((scope, row))
        .and_modify(|n| *n = n.saturating_add(1))
        .or_insert(0);
    Some((scope, row, ord))
}

#[inline]
pub(super) fn finish_view_doc_id((scope, row, ord): (u64, u64, u32)) -> u64 {
    hash_of((4u8, scope, row, ord))
}

/// Formats an ASCII `<prefix><n>` key into a caller-provided stack buffer without allocating.
#[inline]
pub(super) fn fmt_prefixed_usize(buf: &mut [u8; 24], prefix: u8, mut n: usize) -> &str {
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    i -= 1;
    buf[i] = prefix;
    std::str::from_utf8(&buf[i..]).expect("ASCII key")
}

/// A renderer over `cfg` and `style` for tests: the per-draw state a real draw starts empty.
#[cfg(test)]
pub(super) fn test_renderer<'a>(
    cfg: &'a Markdown,
    style: &'a MarkdownStyle,
    sources: Rc<Vec<Source>>,
    tasks: Rc<Vec<Option<(TaskState, usize)>>>,
) -> Renderer<'a> {
    Renderer {
        cfg,
        tail_para_closed: false,
        s: style,
        sources,
        source_base: 0,
        next_source: Cell::new(0),
        next_diff: Cell::new(0),
        tasks,
        task_base: 0,
        next_task: Cell::new(0),
        list_numbers: None,
        current_block_key: RefCell::new("b0".into()),
        current_top_block: Cell::new(0),
        doc_id: None,
        fence_doc: None,
        verified_stream: None,
        code_frame: None,
        block_tables: Cell::new(0),
        table_wire: None,
        active_table: RefCell::new(None),
        trailing_last_line: RefCell::new(None),
        flow: Cell::default(),
        settled_greedy_tail: false,
        allow_inner_memo: true,
        pad_cache: PadCache::default(),
        code_cell_tpl: Default::default(),
    }
}
