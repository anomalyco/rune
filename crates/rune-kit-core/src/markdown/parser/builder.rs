//! Block tree builder: open container stack, nesting depth guards, deep-tail collapsing, inline
//! runs, and image lifting.

use super::super::*;
use super::{BlockMap, Cut, Source, SpanMap, Tail};

/// Maximum open HTML elements under `<body>` in Blink's HTML parser (`kMaximumHTMLParserDOMTreeDepth`
/// = 512, where `AttachLater` reparents only once `StackDepth() > 512`, leaving 511 elements under
/// `<html><body>` while text nodes still attach directly to the current element): 255 nested lists
/// (`<ul><li>` / `<ol><li>`), 1 quote + 255 nested lists, or 510 non-empty `<blockquote>`s.
pub(super) const MAX_ELEMENT_DEPTH: usize = 511;

/// Maximum flattened items/blocks rendered individually inside a past-bound container before the
/// remaining lines are grouped into one selectable, searchable plain block with a count marker.
pub(super) const MAX_FLATTENED_TAIL_ITEMS: usize = 64;

/// Maximum columns kept in a GFM table; cells past this column are dropped the way GFM drops a
/// row's cells past its header's.
pub(in crate::markdown) const MAX_TABLE_COLUMNS: usize = 128;

/// Maximum retained cells (header + non-trailing-empty body cells) stored in a single parsed GFM
/// table. Matches `cache::table_tail::MAX_TABLE_TAIL_CELLS` so incremental tail parsing never
/// diverges from a full-document parse.
pub(in crate::markdown) const MAX_TABLE_PARSED_CELLS: usize = 1 << 18;

/// Maximum nested flex containers on targets without `rune-taffy` stack continuation (`wasm32`,
/// `ios` 1 MiB main thread, `android` 2 MiB `NativeActivity` thread, etc.). `770` preserves all
/// `255` nested lists (`765`, or `767` with the `+2` `g{}`/`c{}` streaming chunk wrappers on a
/// top-level list), `1` quote + `255` lists (`767`), and `10` quotes + `250` lists (`770`; quoted
/// and nested lists are not chunked), while capping pure `<blockquote>` nesting at `385` (`770`
/// flex containers).
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
const MAX_UNGUARDED_LAYOUT_DEPTH: usize = 770;

#[derive(Clone, PartialEq)]
pub(super) enum Fence {
    /// A code block; its language as written, if it names one, and whether its closing fence
    /// has arrived.
    Plain(Option<Rc<str>>, bool),
    /// A diff fence; whether its closing fence has arrived.
    Diff(bool),
    /// A mermaid fence; whether its closing fence has arrived.
    Mermaid(bool),
}

/// An emphasis, strong, strike or link run that has started and not yet ended.
pub(super) struct Open {
    pub(super) start: usize,
    style: Style,
    url: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ListSlot {
    Nested,
    SiblingItems,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum QuoteSlot {
    Nested,
    Merged { stack_len: usize, list_slots_len: usize },
}

pub(super) struct TableContainer {
    pub(super) table: Table,
    pub(super) cells: Vec<Inline>,
    pub(super) head: Vec<SpanMap>,
    pub(super) rows: Vec<Vec<SpanMap>>,
    pub(super) cell_maps: Vec<SpanMap>,
    pub(super) parsed_cells: usize,
}

pub(super) enum Container {
    Root,
    Quote(super::map::QuoteMeta),
    List {
        ordered: bool,
        start: u64,
        items: Vec<Vec<Block>>,
        item_maps: Vec<Vec<BlockMap>>,
    },
    Item(usize),
    Table(Box<TableContainer>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Container>() <= 64);

pub(super) type OpenTable<'a> = (
    &'a mut Table,
    &'a mut Vec<Inline>,
    &'a mut Vec<SpanMap>,
    &'a mut Vec<Vec<SpanMap>>,
    &'a mut Vec<SpanMap>,
);

#[derive(Clone, Copy)]
pub(super) enum InlineKind {
    Para,
    Heading(u8),
    Cell,
}

pub(super) struct Builder {
    /// Open containers: (kind, blocks so far, maps so far).
    pub(super) stack: Vec<(Container, Vec<Block>, Vec<BlockMap>)>,
    pub(super) quote_slots: Vec<QuoteSlot>,
    pub(super) list_slots: Vec<ListSlot>,
    pub(super) past_bound_items: usize,
    pub(super) inline: Option<(InlineKind, Inline, Vec<Open>, SpanMap)>,
    pub(super) code: Option<(String, Fence, SpanMap, bool)>,
    /// The source range of the last paragraph started at the root.
    pub(super) last_root_para: Option<Range<usize>>,
    pub(super) sources: Vec<Source>,
    /// One entry per [`Tag::Item`] in document order (`Some((state, box_offset))` for task items).
    pub(super) tasks: Vec<Option<(TaskState, usize)>>,
    /// The open item's `[~]` box while its text has not passed it: `(task, box start, text start)`.
    pub(super) active: Option<(usize, usize, usize)>,
    /// A strikethrough opened by the `~` of a `[~]` box: its end is dropped too.
    pub(super) skip_strike_end: bool,
    pub(super) block_starts: Vec<usize>,
    pub(super) root_start: usize,
    pub(super) cuts: Vec<Cut>,
    pub(super) autolink: bool,
    pub(super) autolink_code: bool,
    pub(super) image_starts: Vec<usize>,
    pub(super) image_ranges: Vec<(usize, usize)>,
    /// Each open image's source and title, beside `image_starts`.
    pub(super) image_dests: Vec<(String, String)>,
    pub(super) skip_cell: bool,
    pub(super) tail: Tail,
    pub(super) next_details: usize,
    pub(super) in_summary: Option<super::details::SummaryBuf>,
    pub(super) keep_inline_images: bool,
}

impl Builder {
    pub(super) fn new(autolink: bool, autolink_code: bool) -> Self {
        Builder {
            stack: vec![(Container::Root, Vec::new(), Vec::new())],
            quote_slots: Vec::new(),
            list_slots: Vec::new(),
            past_bound_items: 0,
            inline: None,
            code: None,
            last_root_para: None,
            sources: Vec::new(),
            tasks: Vec::new(),
            active: None,
            skip_strike_end: false,
            block_starts: Vec::new(),
            root_start: 0,
            cuts: Vec::new(),
            autolink,
            autolink_code,
            image_starts: Vec::new(),
            image_ranges: Vec::new(),
            image_dests: Vec::new(),
            skip_cell: false,
            tail: Tail::None,
            next_details: 0,
            in_summary: None,
            keep_inline_images: false,
        }
    }

    /// What of a text event at `range` to keep while an item's `[~]` box is pending: `Some(0)`
    /// all of it, `Some(n)` its bytes from `n` on, `None` none (it is all box and blanks).
    pub(super) fn past_active(&mut self, range: &Range<usize>) -> Option<usize> {
        let Some((_, at, end)) = self.active else { return Some(0) };
        if !(at..end).contains(&range.start) {
            // Text outside the box first: the item is not `- [~] text` after all.
            self.drop_active();
            return Some(0);
        }
        if range.end >= end {
            self.active = None;
        }
        let cut = end - range.start;
        (cut < range.len()).then_some(cut)
    }

    /// Forgets a pending `[~]` box, and that its item was a task.
    pub(super) fn drop_active(&mut self) {
        if let Some((task, ..)) = self.active.take() {
            self.tasks[task] = None;
        }
    }

    pub(super) fn depth(&self) -> usize {
        self.stack.len() - 1
    }

    #[inline]
    pub(super) fn layout_fits(&self, add: usize) -> bool {
        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
        {
            let cur: usize = self.stack[1..]
                .iter()
                .enumerate()
                .map(|(idx, (c, _, _))| match c {
                    Container::Quote(_) => 2,
                    // A top-level streaming list (> 32 items) adds `g{}` + `c{}` chunk wrappers.
                    Container::List { .. } => if idx == 0 { 3 } else { 1 },
                    Container::Item(_) => 2,
                    Container::Table(_) => 2,
                    Container::Root => 0,
                })
                .sum();
            cur + add <= MAX_UNGUARDED_LAYOUT_DEPTH
        }
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        {
            let _ = add;
            true
        }
    }

    pub(super) fn emit_deep_tail(&mut self, src: &str, range: Range<usize>) {
        if range.start >= range.end {
            return;
        }
        let (block, bmap) = build_deep_tail(src, range);
        if let Some((Container::List { items, item_maps, .. }, _, _)) = self.stack.last_mut() {
            self.tasks.push(None);
            items.push(vec![block]);
            item_maps.push(vec![bmap]);
        } else {
            self.push(block, bmap);
        }
    }

    pub(super) fn first_merged_quote(&self) -> Option<(usize, usize, usize)> {
        self.quote_slots.iter().enumerate().find_map(|(i, q)| match *q {
            QuoteSlot::Merged { stack_len, list_slots_len } => Some((i, stack_len, list_slots_len)),
            QuoteSlot::Nested => None,
        })
    }

    pub(super) fn unwind_merged_quote(&mut self, q_idx: usize, stack_len: usize, list_slots_len: usize) -> usize {
        self.flush_inline();
        while self.stack.len() > stack_len {
            if matches!(self.stack.last(), Some((Container::List { items, .. }, _, _)) if items.is_empty()) {
                self.stack.pop();
            } else {
                self.pop_container();
            }
        }
        self.list_slots.truncate(list_slots_len);
        let open = self.quote_slots.len() - q_idx;
        self.quote_slots.truncate(q_idx);
        open
    }

    pub(super) fn push(&mut self, b: Block, map: BlockMap) {
        if self.stack.len() == 1 {
            self.block_starts.push(self.root_start);
        }
        let Self { stack, tasks, .. } = self;
        let top = stack.last_mut().unwrap();
        if let Container::List { items, item_maps, .. } = &mut top.0 {
            if let (Some(last_b), Some(last_m)) = (items.last_mut(), item_maps.last_mut()) {
                last_b.push(b);
                last_m.push(map);
            } else {
                tasks.push(None);
                items.push(vec![b]);
                item_maps.push(vec![map]);
            }
            return;
        }
        top.1.push(b);
        top.2.push(map);
    }

    /// Pushes a code block's text: without its final newline, or at the end of input without
    /// any trailing newlines.
    pub(super) fn push_code(&mut self, mut text: String, fence: Fence, mut map: SpanMap, eof: bool, verbatim: bool) {
        let line_ended = text.ends_with('\n');
        if eof {
            text.truncate(text.trim_end_matches(['\n', '\r']).len());
        } else if line_ended {
            text.pop();
            if text.ends_with('\r') {
                text.pop();
            }
        }
        map.truncate_out(text.len());
        let block = code_block(text, &fence);
        let block_map = match &block {
            Block::Code(code) | Block::Mermaid(code) => {
                let (lang, closed) = match fence {
                    Fence::Plain(lang, closed) => (lang, closed),
                    Fence::Mermaid(closed) => (Some("mermaid".into()), closed),
                    Fence::Diff(_) => unreachable!(),
                };
                let coloured = if closed || line_ended { code.len() } else { code.rfind('\n').map_or(0, |i| i + 1) };
                self.sources.push(Source { lang, len: code.len(), coloured, open: !closed, verbatim });
                BlockMap::Code(map)
            }
            Block::Diff(_) => BlockMap::Diff { open: !matches!(fence, Fence::Diff(true)), map },
            _ => BlockMap::Code(map),
        };
        self.push(block, block_map);
    }

    pub(super) fn inline(&mut self) -> &mut (InlineKind, Inline, Vec<Open>, SpanMap) {
        // Tight list items have text without a paragraph.
        self.inline.get_or_insert_with(|| (InlineKind::Para, Inline::default(), Vec::new(), SpanMap::default()))
    }

    pub(super) fn flush_inline(&mut self) {
        if let Some((kind, mut inl, open, mut map)) = self.inline.take() {
            for o in open {
                end_run(&mut inl, o);
            }
            let trimmed = trimmed_len(&inl);
            let trimmed_u32 = u32::try_from(trimmed).unwrap_or(u32::MAX);
            inl.text.truncate(trimmed);
            map.truncate_out(trimmed);
            inl.spans.retain_mut(|s| {
                s.1 = s.1.min(trimmed_u32);
                s.0 < s.1
            });
            inl.links.retain_mut(|s| {
                s.1 = s.1.min(trimmed);
                s.0 < s.1
            });
            let images: Vec<(usize, usize)> = self
                .image_ranges
                .drain(..)
                .filter_map(|(a, b)| {
                    let (a, b) = (a.min(trimmed), b.min(trimmed));
                    (a < b).then_some((a, b))
                })
                .collect();
            if self.autolink || self.autolink_code {
                autolink_inline(&mut inl, &images, self.autolink, self.autolink_code);
            }
            if !images.is_empty() {
                map.set_images(&images);
            }
            self.image_starts.clear();
            if let InlineKind::Cell = kind {
                // Empty cells still hold their column, up to MAX_TABLE_COLUMNS and
                // MAX_TABLE_PARSED_CELLS; trailing empty cells are trimmed when the row closes.
                if let Some((Container::Table(tc), _, _)) = self.stack.last_mut()
                    && tc.cells.len() < MAX_TABLE_COLUMNS
                    && tc.parsed_cells.saturating_add(tc.cells.len()) < MAX_TABLE_PARSED_CELLS
                {
                    tc.cells.push(inl);
                    tc.cell_maps.push(map);
                }
                return;
            }
            if inl.text.is_empty() {
                return;
            }
            self.push(
                match kind {
                    InlineKind::Para | InlineKind::Cell => Block::Para(inl),
                    InlineKind::Heading(l) => Block::Heading(l, inl),
                },
                BlockMap::Inline(map),
            );
        }
    }

    pub(super) fn in_link(&self) -> bool {
        self.inline.as_ref().is_some_and(|(_, _, open, _)| open.iter().any(|o| o.style == Style::Link))
    }

    /// Closes the innermost container into its parent.
    pub(super) fn pop_container(&mut self) {
        self.flush_inline();
        let Some((c, blocks, maps)) = self.stack.pop() else { return };
        match c {
            Container::Item(_) => {
                if let Some((Container::List { items, item_maps, .. }, _, _)) = self.stack.last_mut() {
                    items.push(blocks);
                    item_maps.push(maps);
                }
            }
            Container::List { ordered, start, items, item_maps } => {
                self.push(Block::List { start: ordered.then_some(start), items }, BlockMap::List(item_maps));
            }
            Container::Quote(alert) => self.push(Block::Quote(blocks), BlockMap::Quote(maps, alert)),
            Container::Table(tc) => {
                let TableContainer { table: mut t, mut cells, head, mut rows, mut cell_maps, .. } = *tc;
                if !cells.is_empty() {
                    trim_trailing_empty_cells(&mut cells, &mut cell_maps);
                    t.rows.push(cells);
                    rows.push(cell_maps);
                }
                self.push(Block::Table(t), BlockMap::table(head, rows));
            }
            Container::Root => {}
        }
    }

    /// Lifts the image whose alt text is `start..end` of the paragraph being read out into a
    /// [`Block::Image`] of its own, the text before it ending a paragraph and the text after it
    /// starting one. An image in a heading, a table cell, a link or emphasis stays in the line.
    pub(super) fn lift_image(&mut self, start: usize, end: usize, src: String, title: String) -> bool {
        if self.keep_inline_images || self.in_summary.is_some() { return false; }
        let Some((InlineKind::Para, inl, open, map)) = self.inline.as_mut() else { return false };
        // An image still arriving (no source yet) stays its alt text until it is whole.
        if !open.is_empty() || end > inl.text.len() || src.is_empty() {
            return false;
        }
        let alt = inl.text[start..end].to_owned();
        let mut alt_map = SpanMap::default();
        for e in &map.0 {
            let (src, out) = (e.src(), e.out());
            let overlap = start.max(out.start)..end.min(out.end);
            if !overlap.is_empty() {
                let source = if src.len() == out.len() {
                    src.start + (overlap.start - out.start)..src.start + (overlap.end - out.start)
                } else { src };
                alt_map.push_raw(source, overlap.start - start..overlap.end - start);
            }
        }
        let start_u32 = u32::try_from(start).unwrap_or(u32::MAX);
        inl.text.truncate(start);
        inl.spans.retain_mut(|s| {
            s.1 = s.1.min(start_u32);
            s.0 < s.1
        });
        inl.links.retain_mut(|s| {
            s.1 = s.1.min(start);
            s.0 < s.1
        });
        map.truncate_out(start);
        self.flush_inline();
        self.push(Block::Image { src, alt, title }, BlockMap::Inline(alt_map));
        self.inline = Some((InlineKind::Para, Inline::default(), Vec::new(), SpanMap::default()));
        true
    }

    pub(super) fn table(&mut self) -> Option<OpenTable<'_>> {
        match self.stack.last_mut() {
            Some((Container::Table(tc), _, _)) => {
                let TableContainer { table, cells, head, rows, cell_maps, .. } = &mut **tc;
                Some((table, cells, head, rows, cell_maps))
            }
            _ => None,
        }
    }

    pub(super) fn table_cell_budget_exhausted(&self) -> bool {
        matches!(
            self.stack.last(),
            Some((Container::Table(tc), _, _))
                if tc.parsed_cells.saturating_add(tc.cells.len()) >= MAX_TABLE_PARSED_CELLS
        )
    }

    pub(super) fn finish_table_head(&mut self) {
        self.flush_inline();
        if let Some((Container::Table(tc), _, _)) = self.stack.last_mut() {
            tc.table.head = std::mem::take(&mut tc.cells);
            tc.head = std::mem::take(&mut tc.cell_maps);
            tc.parsed_cells = tc.parsed_cells.saturating_add(tc.table.head.len());
        }
    }

    pub(super) fn finish_table_row(&mut self) {
        self.flush_inline();
        if let Some((Container::Table(tc), _, _)) = self.stack.last_mut() {
            trim_trailing_empty_cells(&mut tc.cells, &mut tc.cell_maps);
            tc.parsed_cells = tc.parsed_cells.saturating_add(tc.cells.len());
            tc.table.rows.push(std::mem::take(&mut tc.cells));
            tc.rows.push(std::mem::take(&mut tc.cell_maps));
        }
    }
}

fn trim_trailing_empty_cells(cells: &mut Vec<Inline>, maps: &mut Vec<SpanMap>) {
    while let (Some(inl), Some(map)) = (cells.last(), maps.last()) {
        if inl.text.is_empty()
            && inl.spans.is_empty()
            && inl.links.is_empty()
            && map.0.is_empty()
            && map.1.is_empty()
        {
            cells.pop();
            maps.pop();
        } else {
            break;
        }
    }
}

/// `inl`'s text without trailing whitespace, keeping a closed inline code span's closing
/// `CodePad` (`CLOSE` or `LINK_CLOSE`) so blocks ending in inline code count the chip's
/// inline-end padding in width, wrapping and alignment, as Chromium does for `padding-inline-end`.
/// Streaming code spans that are still open drop their closing pad in `stream::drop_closing_pad`.
fn trimmed_len(inl: &Inline) -> usize {
    let text = inl.text.trim_end();
    if let Some(rest) = text.strip_suffix('\u{2069}')
        && let Some(pad) = inl.spans.iter().rev().find(|s| s.2 == Style::CodePad && s.0 as usize == rest.len())
    {
        return pad.1 as usize;
    }
    text.len()
}

fn code_block(text: String, fence: &Fence) -> Block {
    match fence {
        Fence::Plain(..) => Block::Code(text),
        Fence::Diff(_) => Block::Diff(text),
        Fence::Mermaid(_) => Block::Mermaid(text),
    }
}

/// Builds a single plain [`Block::Para`] and [`BlockMap::DeepTail`] covering `src[range]`,
/// stripping each line's outer container indentation (`' '`, `'\t'`, `'>'`) while mapping every
/// kept byte 1-to-1 back to `src` so Find, highlights, selection and copy preserve all lines.
pub(in crate::markdown) fn build_deep_tail(src: &str, range: Range<usize>) -> (Block, BlockMap) {
    let bytes = src.as_bytes();
    let mut pos = range.start;
    let end = range.end.min(bytes.len());
    let mut out = String::new();
    let mut map = SpanMap::default();
    let mut lines = 0usize;

    while pos < end {
        let nl = bytes[pos..end].iter().position(|&b| b == b'\n').map_or(end, |d| pos + d);
        let line_end = if nl > pos && bytes[nl - 1] == b'\r' { nl - 1 } else { nl };
        let mut k = pos;
        while k < line_end {
            match bytes[k] {
                b' ' | b'\t' => k += 1,
                b'>' => {
                    k += 1;
                    if k < line_end && bytes[k] == b' ' {
                        k += 1;
                    }
                }
                _ => break,
            }
        }
        if k < line_end {
            lines += 1;
            if !out.is_empty() {
                let nl_out = out.len();
                out.push('\n');
                if pos > range.start && bytes[pos - 1] == b'\n' {
                    map.push(pos - 1..pos, nl_out..nl_out + 1);
                }
            }
            let o0 = out.len();
            out.push_str(&src[k..line_end]);
            map.push(k..line_end, o0..out.len());
        }
        pos = if nl < end { nl + 1 } else { end };
    }
    (
        Block::Para(Inline { text: out, spans: Vec::new(), links: Vec::new() }),
        BlockMap::DeepTail { lines: u32::try_from(lines.max(1)).unwrap_or(u32::MAX), map },
    )
}

pub(in crate::markdown) fn line_indent_cols(line: &[u8]) -> (usize, bool, bool) {
    let mut i = 0usize;
    let mut cols = 0usize;
    while i < line.len() {
        match line[i] {
            b' ' => { cols += 1; i += 1; }
            b'\t' => { cols += 4; i += 1; }
            b'>' => {
                cols += 2;
                i += 1;
                if i < line.len() && line[i] == b' ' { i += 1; }
            }
            b'\r' => i += 1,
            _ => break,
        }
    }
    let rest = &line[i..];
    let fence = rest.starts_with(b"```") || rest.starts_with(b"~~~");
    (cols, i == line.len(), fence)
}

pub(super) fn open(b: &mut Builder, style: Style, url: Option<String>) {
    let inl = b.inline();
    let start = inl.1.text.len();
    inl.2.push(Open { start, style, url });
}

pub(super) fn close(b: &mut Builder) {
    let (_, inl, open, _) = b.inline();
    if let Some(o) = open.pop() {
        end_run(inl, o);
    }
}

/// Ends run `o` at the current end of the text.
fn end_run(inl: &mut Inline, o: Open) {
    let end = inl.text.len();
    if push_span(&mut inl.spans, o.start, end, o.style)
        && let Some(url) = o.url
    {
        inl.links.push((o.start, end, url));
    }
}
