//! Explicit stack for rendering nested blocks, block quotes and lists.

use super::window::default_block_key_cow;
use super::{cap_prose_width, is_prose_block, list_container, list_item_gap, list_real_count};
use crate::markdown::render::chunks::{BlockCursor, LEAF_SIZE, note_memo_lookup};
use crate::markdown::render::{Flow, Lead, Renderer, collapsed, fmt_prefixed_usize};
use crate::markdown::{Block, BlockMap, MarkdownStyle, QuoteFrame, TaskState, bidi, memo, plain};
use rune::{El, col, el, row};
use std::borrow::Cow;
use std::rc::Rc;

type PendingItem = (usize, f32, Option<(TaskState, usize)>, bool);

/// Static item keys `"i0"`..`"i63"` to avoid `format!("i{k}")` heap allocations for unmemoised
/// list items and memo cache misses.
const ITEM_KEYS: [&str; 64] = [
    "i0", "i1", "i2", "i3", "i4", "i5", "i6", "i7",
    "i8", "i9", "i10", "i11", "i12", "i13", "i14", "i15",
    "i16", "i17", "i18", "i19", "i20", "i21", "i22", "i23",
    "i24", "i25", "i26", "i27", "i28", "i29", "i30", "i31",
    "i32", "i33", "i34", "i35", "i36", "i37", "i38", "i39",
    "i40", "i41", "i42", "i43", "i44", "i45", "i46", "i47",
    "i48", "i49", "i50", "i51", "i52", "i53", "i54", "i55",
    "i56", "i57", "i58", "i59", "i60", "i61", "i62", "i63",
];

#[inline]
fn item_key(k: usize) -> Cow<'static, str> {
    match ITEM_KEYS.get(k) {
        Some(&s) => Cow::Borrowed(s),
        None => Cow::Owned(format!("i{k}")),
    }
}

pub(super) fn item_counts(item: &[Block], ipre: Option<&memo::PreItem>) -> (usize, usize, usize) {
    let src_n = ipre.map_or_else(|| item.iter().map(memo::source_count).sum::<usize>(), |p| p.src_n() as usize);
    let diff_n = ipre.map_or_else(|| item.iter().map(memo::diff_count).sum::<usize>(), |p| p.diff_n() as usize);
    let task_n = ipre.map_or_else(|| item.iter().map(memo::task_count).sum::<usize>(), |p| p.task_n() as usize);
    (src_n, diff_n, task_n)
}

/// Appends `child` to `parent` in place, reserving capacity for `remaining` children (including
/// `child`) through `EL_POOL` when `parent` still holds an unallocated empty `children` buffer.
#[inline]
fn push_child_hinted(parent: &mut El, child: El, remaining: usize) {
    if parent.children.capacity() == 0 && remaining > 1 {
        parent.reserve_children_pooled(remaining);
    }
    parent.push_child(child);
}

fn finish_block_el(
    child_el: El,
    dir: Option<rune::Direction>,
    prose_width: Option<f32>,
    prose_center: bool,
    key: &str,
    top: f32,
) -> El {
    let drawn = if child_el.key_ref().is_some() {
        col().w_full().child(child_el)
    } else {
        child_el
    };
    let drawn = bidi::directed(drawn, dir);
    cap_prose_width(drawn, prose_width, prose_center).key(key).mt(top)
}

pub(super) enum RenderFrame<'a> {
    Blocks {
        blocks: &'a [Block],
        pre: Option<&'a [Rc<memo::PreBlock>]>,
        maps: &'a [BlockMap],
        names: Vec<String>,
        base_idx: usize,
        top_level: bool,
        trailing_end: bool,
        trailing_row: bool,
        in_item: bool,
        open_tail: bool,
        allow_memo: bool,
        idx: usize,
        prev_mb: f32,
        after_heading: bool,
        last_dir: Option<rune::Direction>,
        col: El,
        pending: Option<(Cow<'static, str>, f32, bool, bool, Option<rune::Direction>)>,
    },
    Quote {
        quote_block: &'a Block,
        quote_dir: Option<rune::Direction>,
        inner: &'a [Block],
        inner_maps: &'a [BlockMap],
        saved_flow: Flow,
        first_task: usize,
    },
    List {
        list_dir: Option<rune::Direction>,
        start: Option<u64>,
        items: &'a [Vec<Block>],
        pre_items: Option<&'a [memo::PreItem]>,
        item_maps: &'a [Vec<BlockMap>],
        saved_flow: Flow,
        indent: f32,
        space: Option<f32>,
        open_tail: bool,
        allow_memo: bool,
        idx: usize,
        col: El,
        pending_item: Option<PendingItem>,
    },
}

impl<'a> RenderFrame<'a> {
    /// A block list frame at its start, with no pending block.
    pub(super) fn blocks(
        blocks: &'a [Block],
        pre: Option<&'a [Rc<memo::PreBlock>]>,
        maps: &'a [BlockMap],
        top_level: bool,
        in_item: bool,
        open_tail: bool,
        allow_memo: bool,
        col: El,
    ) -> Self {
        RenderFrame::Blocks {
            blocks,
            pre,
            maps,
            names: Vec::new(),
            base_idx: 0,
            top_level,
            trailing_end: top_level,
            trailing_row: top_level,
            in_item,
            open_tail,
            allow_memo,
            idx: 0,
            prev_mb: 0.0,
            after_heading: false,
            last_dir: None,
            col,
            pending: None,
        }
    }

    pub(super) fn quote(
        quote_block: &'a Block,
        quote_dir: Option<rune::Direction>,
        inner: &'a [Block],
        inner_maps: &'a [BlockMap],
        saved_flow: Flow,
        first_task: usize,
    ) -> Self {
        RenderFrame::Quote { quote_block, quote_dir, inner, inner_maps, saved_flow, first_task }
    }

    pub(super) fn list(
        s: &MarkdownStyle,
        list_dir: Option<rune::Direction>,
        start: Option<u64>,
        items: &'a [Vec<Block>],
        pre_items: Option<&'a [memo::PreItem]>,
        item_maps: &'a [Vec<BlockMap>],
        saved_flow: Flow,
        open_tail: bool,
        allow_memo: bool,
    ) -> Self {
        let (indent, space) = s.list_column(start, list_real_count(items.len(), item_maps), saved_flow.lists > 0);
        RenderFrame::List {
            list_dir,
            start,
            items,
            pre_items,
            item_maps,
            saved_flow,
            indent,
            space,
            open_tail,
            allow_memo,
            idx: 0,
            col: list_container(start),
            pending_item: None,
        }
    }
}

impl Renderer<'_> {
    pub(super) fn list_item_flow(
        &self,
        sf: Flow,
        indent: f32,
        start: Option<u64>,
        k: usize,
        task: Option<(TaskState, usize)>,
        is_deep_tail: bool,
    ) -> Flow {
        if is_deep_tail {
            return Flow { lists: sf.lists + 1, inset: sf.inset + indent, cols: sf.cols, lead: None, ..sf };
        }
        let lead = match (task, start) {
            (Some((state, _)), _) => Lead::Task(state),
            (None, Some(num)) => Lead::Number(num.saturating_add(k as u64)),
            (None, None) => Lead::Bullet,
        };
        let item_inset = if task.is_some() { self.s.task_inset(indent) } else { indent };
        Flow {
            lists: sf.lists + 1,
            inset: sf.inset + item_inset,
            cols: sf.cols + lead.width(),
            lead: Some((sf.cols, lead, if k == 0 && sf.lists == 0 { 2 } else { 1 })),
            ..sf
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn settled_list_item_digest(
        &self,
        item: &[Block],
        ipre: Option<&memo::PreItem>,
        imap: &[BlockMap],
        srcs: (usize, usize),
        tasks: (usize, usize),
        k: usize,
        gap_mt: f32,
        indent: f32,
        item_dir: Option<rune::Direction>,
        start: Option<u64>,
        task_state: Option<TaskState>,
        set_size: Option<usize>,
    ) -> Option<(u64, u64)> {
        self.settled_item_digest(item, ipre, imap, srcs, tasks, |h| {
            let dir_bits: u64 = match item_dir {
                None => 0,
                Some(rune::Direction::Ltr) => 1,
                Some(rune::Direction::Rtl) => 2,
                Some(rune::Direction::Auto) => 3,
            };
            let task_bits: u64 = match task_state {
                None => 0,
                Some(TaskState::Open) => 1,
                Some(TaskState::Active) => 2,
                Some(TaskState::Done) => 3,
            };
            let flags = 4u64
                | (dir_bits << 3)
                | (task_bits << 5)
                | (u64::from(start.is_some()) << 7)
                | (u64::from(set_size.is_some()) << 8);
            let metrics = u64::from(gap_mt.to_bits()) | (u64::from(indent.to_bits()) << 32);
            memo::write_u64s([flags, k as u64, metrics, start.unwrap_or(0), set_size.unwrap_or(0) as u64], h);
        })
    }

    /// Renders a settled list item's body column, avoiding a heap-allocated frame stack when the
    /// item holds a single leaf block (the common case for Markdown bullets and numbered items).
    pub(super) fn render_settled_item_body(
        &self,
        item: &[Block],
        ipre: Option<&memo::PreItem>,
        imap: &[BlockMap],
        dirs: &bidi::Dirs,
        qpc: &mut plain::QuotePlainCache,
    ) -> El {
        const EMPTY: &BlockMap = &BlockMap::None;
        if let [b] = item
            && !matches!(b, Block::List { .. } | Block::Quote(_))
            && !(self.streaming && matches!(b, Block::Code(c) if c.is_empty()))
        {
            let map = imap.first().unwrap_or(EMPTY);
            let pb = ipre.and_then(|p| p.inner.first()).map(Rc::as_ref);
            let own = pb.map_or_else(|| dirs.of(b), |p| p.dir);
            let prose = !matches!(b, Block::Code(_) | Block::Diff(_) | Block::Mermaid(_) | Block::Image { .. } | Block::Rule);
            let dir = prose.then_some(own).flatten();
            let child_el = self.leaf_block(b, pb, map, false, false, "b0");
            let drawn = finish_block_el(child_el, dir, None, self.s.prose_center, "b0", 0.0);
            let mut body = col().w_full();
            body.push_child(drawn);
            return body;
        }
        self.run_frames(
            vec![RenderFrame::blocks(item, ipre.map(|p| &*p.inner), imap, false, true, false, false, col().w_full())],
            dirs,
            qpc,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn finish_list_item(
        &self,
        start: Option<u64>,
        k: usize,
        indent: f32,
        space: &mut Option<f32>,
        gap_mt: f32,
        item: &[Block],
        item_body: El,
        item_dir: Option<rune::Direction>,
        task: Option<(TaskState, usize)>,
        is_deep_tail: bool,
        set_size: Option<usize>,
    ) -> El {
        let row_el = if is_deep_tail {
            row().key(item_key(k)).w_full().mt(gap_mt).pl(indent).child(item_body.shrink())
        } else if let Some((state, marker_offset)) = task {
            self.task_item_body((k, set_size), indent, item, item_body, marker_offset, state).mt(gap_mt)
        } else {
            let marker = self.with_reveal(self.list_marker(start, k, indent, space));
            let marker = if start.is_some() { marker.role("list-marker") } else { marker.a11y_hidden() };
            let mut r = row().key(item_key(k)).role("listitem").w_full().mt(gap_mt)
                .child(marker)
                .child(item_body.shrink());
            if let Some(sz) = set_size {
                r = r.position_in_set(k + 1, sz);
            }
            r
        };
        bidi::directed(row_el, item_dir)
    }

    pub(super) fn unmemoised_block(
        &self,
        b: &Block,
        pb: Option<&memo::PreBlock>,
        map: &BlockMap,
        dirs: &bidi::Dirs,
        quote_plain_cache: &mut plain::QuotePlainCache,
        top_level: bool,
    ) -> El {
        match b {
            Block::Quote(inner) => {
                let inner_maps = match map { BlockMap::Quote(m) => m.as_slice(), _ => &[][..] };
                let q = self.s.quote;
                let saved = self.flow.get();
                let first_task = self.next_task.get();
                let quote_dir = pb.map_or_else(|| dirs.of(b), |p| p.dir);
                self.flow.set(Flow { ink: q.text.or(saved.ink), inset: saved.inset + q.width + q.pad, quoted: true, ..saved });
                self.run_frames(
                    vec![
                        RenderFrame::quote(b, quote_dir, inner, inner_maps, saved, first_task),
                        RenderFrame::blocks(inner, pb.map(memo::PreBlock::inner), inner_maps, false, false, false, false, col().w_full()),
                    ],
                    dirs,
                    quote_plain_cache,
                    None,
                )
            }
            Block::List { start, items } => {
                let item_maps = match map { BlockMap::List(m) => m.as_slice(), _ => &[][..] };
                let saved = self.flow.get();
                let list_dir = pb.map_or_else(|| dirs.of(b), |p| p.dir);
                self.run_frames(
                    vec![RenderFrame::list(self.s, list_dir, *start, items, pb.map(memo::PreBlock::items), item_maps, saved, false, false)],
                    dirs,
                    quote_plain_cache,
                    None,
                )
            }
            _ => self.leaf_block(b, pb, map, top_level, false, ""),
        }
    }

    pub(super) fn run_frames<'a>(
        &self,
        mut stack: Vec<RenderFrame<'a>>,
        dirs: &bidi::Dirs,
        quote_plain_cache: &mut plain::QuotePlainCache,
        mut out_cursor: Option<&mut BlockCursor>,
    ) -> El {
        const EMPTY: &BlockMap = &BlockMap::None;
        let mut ret: Option<El> = None;

        while let Some(top_frame) = stack.last_mut() {
            match top_frame {
                RenderFrame::Blocks { blocks, pre, maps, names, base_idx, top_level, trailing_end, trailing_row: _, in_item, open_tail, allow_memo, idx, prev_mb, after_heading, last_dir, col: cur_col, pending } => {
                    if let Some(child_el) = ret.take() {
                        let (key, top, prose, cap_prose, own) = pending.take().unwrap();
                        let dir = prose.then(|| own.or(*last_dir)).flatten();
                        if own.is_some() { *last_dir = own; }
                        let drawn = finish_block_el(
                            child_el,
                            dir,
                            self.s.prose_width.filter(|_| cap_prose),
                            self.s.prose_center,
                            &key,
                            top,
                        );
                        push_child_hinted(cur_col, drawn, blocks.len().saturating_sub(idx.saturating_sub(1)));
                        continue;
                    }
                    let mut descended = false;
                    let blocks_slice = *blocks;
                    let pre_slice = *pre;
                    let maps_slice = *maps;
                    while *idx < blocks_slice.len() {
                        let i = *idx;
                        *idx += 1;
                        let b = &blocks_slice[i];
                        if self.streaming && matches!(b, Block::Code(c) if c.is_empty()) {
                            let n = self.next_source.get();
                            if self.source_at(n).is_some_and(|s| s.open && s.len == 0) {
                                self.next_source.set(n + 1);
                                continue;
                            }
                        }
                        let abs_i = *base_idx + i;
                        let (mt, mb) = collapsed(b, self.s, abs_i, *in_item);
                        let top = match b {
                            _ if abs_i == 0 => {
                                if *top_level && self.s.lead_heading_margin && matches!(b, Block::Heading(..)) {
                                    mt
                                } else {
                                    0.0
                                }
                            }
                            Block::Heading(..) | Block::Rule | Block::Image { .. } => mt.max(*prev_mb),
                            _ if *after_heading => *prev_mb,
                            _ => mt.max(*prev_mb),
                        };
                        *prev_mb = mb;
                        *after_heading = matches!(b, Block::Heading(..));
                        if *top_level {
                            self.current_top_block.set(abs_i);
                        }
                        let mut key_buf = [0u8; 24];
                        let key = if names.is_empty() {
                            fmt_prefixed_usize(&mut key_buf, b'b', abs_i)
                        } else {
                            names[i].as_str()
                        };
                        if *top_level && self.on_task.is_some() && !self.tasks_read_only {
                            self.current_block_key.replace(Rc::from(key));
                        }
                        if abs_i > 0 { self.flow.set(Flow { lead: None, ..self.flow.get() }); }
                        let map = maps_slice.get(i).unwrap_or(EMPTY);
                        let pb = pre_slice.and_then(|ps| ps.get(i)).map(Rc::as_ref);
                        let own = pb.map_or_else(|| dirs.of(b), |p| p.dir);
                        let prose = !matches!(b, Block::Code(_) | Block::Diff(_) | Block::Mermaid(_) | Block::Image { .. } | Block::Rule);
                        // With centred prose, every top-level block but a table is capped and
                        // centred; a table sizes and centres itself (see `style::prose_center`).
                        let cap_prose = *top_level
                            && (is_prose_block(b) || (self.s.prose_center && !matches!(b, Block::Table(_))));
                        let dir = prose.then(|| own.or(*last_dir)).flatten();
                        let child_open_tail = *open_tail && i + 1 == blocks_slice.len();
                        let is_deep_tail = matches!((b, map), (Block::Para(_), BlockMap::DeepTail { .. }));
                        let attach_trailing = *trailing_end
                            && i + 1 == blocks_slice.len()
                            && matches!(b, Block::Para(_))
                            && !is_deep_tail
                            && self.trailing_last_line.borrow().is_some();
                        let can_memo_here = *allow_memo
                            && !child_open_tail
                            && !(self.streaming && is_deep_tail)
                            && !attach_trailing;
                        if can_memo_here {
                            let (src_at, src_n) = (self.next_source.get(), pb.map_or_else(|| memo::source_count(b), |p| p.src_n() as usize));
                            let (diff_at, diff_n) = (self.next_diff.get(), pb.map_or_else(|| memo::diff_count(b), |p| p.diff_n() as usize));
                            let (task_at, task_n) = (self.next_task.get(), pb.map_or_else(|| memo::task_count(b), |p| p.task_n() as usize));
                            if let Some(digest) = self.settled_block_digest(b, pb, map, key, top, dir, cap_prose, (src_at, src_n), (task_at, task_n)) {
                                note_memo_lookup();
                                let cached_el = rune::memo::cached(digest, || {
                                    memo::note_block_build();
                                    self.next_source.set(src_at);
                                    self.next_diff.set(diff_at);
                                    self.next_task.set(task_at);
                                    let mut sub_qpc = plain::QuotePlainCache::default();
                                    let child_el = self.unmemoised_block(b, pb, map, dirs, &mut sub_qpc, *top_level);
                                    debug_assert_eq!(self.next_source.get(), src_at + src_n);
                                    debug_assert_eq!(self.next_diff.get(), diff_at + diff_n);
                                    debug_assert_eq!(self.next_task.get(), task_at + task_n);
                                    finish_block_el(
                                        child_el,
                                        dir,
                                        self.s.prose_width.filter(|_| cap_prose),
                                        self.s.prose_center,
                                        key,
                                        top,
                                    )
                                });
                                self.next_source.set(src_at + src_n);
                                self.next_diff.set(diff_at + diff_n);
                                self.next_task.set(task_at + task_n);
                                if own.is_some() { *last_dir = own; }
                                push_child_hinted(cur_col, cached_el, blocks_slice.len() - i);
                                continue;
                            }
                        }
                        let am = *allow_memo;
                        match b {
                            Block::Quote(inner) => {
                                let pending_key = if names.is_empty() {
                                    default_block_key_cow(abs_i)
                                } else {
                                    Cow::Owned(std::mem::take(&mut names[i]))
                                };
                                *pending = Some((pending_key, top, prose, cap_prose, own));
                                let inner_maps = match map { BlockMap::Quote(m) => m.as_slice(), _ => &[][..] };
                                let q = self.s.quote;
                                let saved = self.flow.get();
                                let first_task = self.next_task.get();
                                self.flow.set(Flow { ink: q.text.or(saved.ink), inset: saved.inset + q.width + q.pad, quoted: true, ..saved });
                                stack.push(RenderFrame::quote(b, own, inner, inner_maps, saved, first_task));
                                stack.push(RenderFrame::blocks(inner, pb.map(memo::PreBlock::inner), inner_maps, false, false, child_open_tail, am, col().w_full()));
                                descended = true;
                                break;
                            }
                            Block::List { start, items } => {
                                let pending_key = if names.is_empty() {
                                    default_block_key_cow(abs_i)
                                } else {
                                    Cow::Owned(std::mem::take(&mut names[i]))
                                };
                                *pending = Some((pending_key, top, prose, cap_prose, own));
                                let item_maps = match map { BlockMap::List(m) => m.as_slice(), _ => &[][..] };
                                let saved = self.flow.get();
                                stack.push(RenderFrame::list(self.s, own, *start, items, pb.map(memo::PreBlock::items), item_maps, saved, child_open_tail, am));
                                descended = true;
                                break;
                            }
                            _ => {
                                let mut child_el = self.leaf_block(b, pb, map, *top_level, child_open_tail, key);
                                if let (true, Block::Para(_), Some(lines)) = (child_open_tail, b, self.reveal_lines) {
                                    child_el = self.revealing(child_el, lines);
                                }
                                if attach_trailing
                                    && let Some((gap, trailing_child)) = self.trailing_last_line.borrow_mut().take()
                                {
                                    child_el = child_el.trailing_on_last_line(gap, trailing_child);
                                }
                                let drawn = finish_block_el(
                                    child_el,
                                    dir,
                                    self.s.prose_width.filter(|_| cap_prose),
                                    self.s.prose_center,
                                    key,
                                    top,
                                );
                                if own.is_some() { *last_dir = own; }
                                push_child_hinted(cur_col, drawn, blocks_slice.len() - i);
                            }
                        }
                    }
                    if !descended {
                        let Some(RenderFrame::Blocks { col: mut done, blocks: done_blocks, trailing_row, prev_mb, after_heading, last_dir, .. }) = stack.pop() else { unreachable!() };
                        if stack.is_empty()
                            && let Some(c) = out_cursor.as_deref_mut()
                        {
                            *c = BlockCursor { prev_mb, after_heading, last_dir };
                        }
                        if trailing_row {
                            done = self.append_unattached_trailing(done, done_blocks);
                        }
                        ret = Some(done);
                    }
                }
                RenderFrame::Quote { .. } => {
                    let Some(RenderFrame::Quote { quote_block, quote_dir, inner, inner_maps, saved_flow, first_task }) = stack.pop() else { unreachable!() };
                    let drawn = ret.take().unwrap();
                    self.flow.set(saved_flow);
                    let q = self.s.quote;
                    let quote = bidi::directed(
                        row().role("blockquote").w_full()
                            .child(el().w(q.width).h_full().radius((q.width / 2.0).min(1.0)).fill(self.s.quote_rule))
                            .child(drawn.shrink().pl(q.pad)),
                        quote_dir,
                    );
                    ret = Some(match &self.quote_frame {
                        Some(f) => {
                            let txt = self.plain_text_rc(quote_block, inner, inner_maps, first_task, Flow { lead: None, ..saved_flow }, quote_plain_cache);
                            f(quote, &QuoteFrame { text: &txt })
                        }
                        None => quote,
                    });
                }
                RenderFrame::List { start, items, pre_items, item_maps, saved_flow, indent, space, open_tail, allow_memo, idx, col: list_col, pending_item, .. } => {
                    let n = items.len();
                    if *idx == 0
                        && pending_item.is_none()
                        && self.streaming
                        && *allow_memo
                        && saved_flow.lists == 0
                        && !saved_flow.quoted
                        && n > LEAF_SIZE
                    {
                        let Some(RenderFrame::List {
                            list_dir, start, items, pre_items, item_maps, saved_flow, indent, mut space, open_tail, col: list_col, ..
                        }) = stack.pop() else { unreachable!() };
                        let done = self.render_chunked_list(
                            start, items, pre_items, item_maps, saved_flow, indent, &mut space, open_tail, list_col, dirs, quote_plain_cache,
                        );
                        self.flow.set(saved_flow);
                        ret = Some(bidi::directed(done, list_dir));
                        continue;
                    }
                    let real_n = list_real_count(n, item_maps);
                    let set_size = (!(self.streaming && *open_tail)).then_some(real_n);
                    if let Some(item_body) = ret.take() {
                        let (k, gap_mt, task, is_deep_tail) = pending_item.take().unwrap();
                        let item_dir = (*pre_items)
                            .and_then(|ps| ps.get(k))
                            .map_or_else(|| dirs.of_slice(&items[k]), memo::PreItem::dir);
                        let item_el = self.finish_list_item(
                            *start, k, *indent, space, gap_mt, &items[k], item_body, item_dir, task, is_deep_tail, set_size,
                        );
                        push_child_hinted(list_col, item_el, n - k);
                        continue;
                    }
                    if *idx < n {
                        let k = *idx;
                        *idx += 1;
                        let items_slice = *items;
                        let pre_items_slice = *pre_items;
                        let imaps_slice = *item_maps;
                        let item = &items_slice[k];
                        let ipre = pre_items_slice.and_then(|ps| ps.get(k));
                        let imap = imaps_slice.get(k).map_or(&[][..], Vec::as_slice);
                        let is_deep_tail = matches!(imap, [BlockMap::DeepTail { .. }]);
                        let item_open_tail = *open_tail && k + 1 == n;
                        let am = *allow_memo;
                        let gap_mt = list_item_gap(self.s, items_slice, k);
                        let task_idx = self.next_task.get();
                        self.next_task.set(task_idx + 1);
                        let sf = *saved_flow;
                        let ind = *indent;
                        let st = *start;
                        let task = if is_deep_tail { None } else { self.task_at(task_idx).flatten() };
                        self.flow.set(self.list_item_flow(sf, ind, st, k, task, is_deep_tail));
                        if is_deep_tail {
                            *pending_item = Some((k, gap_mt, None, true));
                            stack.push(RenderFrame::blocks(item, ipre.map(|p| &*p.inner), imap, false, true, item_open_tail, false, col().w_full()));
                        } else {
                            let task_memo_ok = task.is_none() || self.on_task.is_none() || self.tasks_read_only;
                            if task_memo_ok && am && !item_open_tail {
                                let (src_n, diff_n, task_n) = item_counts(item, ipre);
                                let (src_at, diff_at, task_at) =
                                    (self.next_source.get(), self.next_diff.get(), self.next_task.get());
                                let item_dir = ipre.map_or_else(|| dirs.of_slice(item), memo::PreItem::dir);
                                if let Some(row_digest) = self.settled_list_item_digest(
                                    item, ipre, imap, (src_at, src_n), (task_at, task_n),
                                    k, gap_mt, ind, item_dir, st, task.map(|(state, _)| state), set_size,
                                ) {
                                    let item_el = rune::memo::cached(row_digest, || {
                                        memo::note_block_build();
                                        self.next_source.set(src_at);
                                        self.next_diff.set(diff_at);
                                        self.next_task.set(task_at);
                                        let mut sub_qpc = plain::QuotePlainCache::default();
                                        let body = self.render_settled_item_body(item, ipre, imap, dirs, &mut sub_qpc);
                                        debug_assert_eq!(self.next_source.get(), src_at + src_n);
                                        debug_assert_eq!(self.next_diff.get(), diff_at + diff_n);
                                        debug_assert_eq!(self.next_task.get(), task_at + task_n);
                                        self.finish_list_item(
                                            st, k, ind, space, gap_mt, item, body, item_dir, task, false, set_size,
                                        )
                                    });
                                    self.next_source.set(src_at + src_n);
                                    self.next_diff.set(diff_at + diff_n);
                                    self.next_task.set(task_at + task_n);
                                    push_child_hinted(list_col, item_el, n - k);
                                    continue;
                                }
                            }
                            *pending_item = Some((k, gap_mt, task, false));
                            stack.push(RenderFrame::blocks(item, ipre.map(|p| &*p.inner), imap, false, true, item_open_tail, am, col().w_full()));
                        }
                    } else {
                        let Some(RenderFrame::List { list_dir, saved_flow, col: done, .. }) = stack.pop() else { unreachable!() };
                        self.flow.set(saved_flow);
                        ret = Some(bidi::directed(done, list_dir));
                    }
                }
            }
        }
        ret.unwrap()
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use rune::el::ElFlags;
    use rune::{col, el};

    use crate::markdown::{Markdown, MarkdownStyle};

    use super::{item_key, push_child_hinted};

    #[test]
    fn list_item_keys_match_formatted_strings() {
        for k in 0..=70 {
            let got = item_key(k);
            let expected = format!("i{k}");
            assert_eq!(&*got, expected);
            assert_eq!(matches!(got, Cow::Borrowed(_)), k < 64);
        }
    }

    #[test]
    fn push_child_hinted_pre_sizes_once_reuses_pool_and_matches_flags() {
        std::thread::spawn(|| {
            let mut parent = col().w_full();
            let mut baseline = col().w_full();
            let mut first_ptr = 0usize;
            for i in 0..12 {
                let key = format!("k{i}");
                let mut child = el().key(key.clone());
                let mut base_child = el().key(key);
                if i == 0 {
                    child.flags.set(ElFlags::HAS_PORTAL, true);
                    base_child.flags.set(ElFlags::HAS_PORTAL, true);
                }
                push_child_hinted(&mut parent, child, 12 - i);
                baseline = baseline.child(base_child);
                if i == 0 {
                    first_ptr = parent.children.as_ptr().addr();
                    assert_eq!(parent.children.capacity(), 12);
                } else {
                    assert_eq!(parent.children.as_ptr().addr(), first_ptr);
                }
            }
            assert_eq!(parent.children.len(), 12);
            assert!(parent.flags.has(ElFlags::HAS_PORTAL));
            assert!(parent.flags == baseline.flags);
            for (i, c) in parent.children.iter().enumerate() {
                assert_eq!(c.key_ref(), Some(format!("k{i}").as_str()));
            }
            // Drop `parent` while keeping `baseline` (capacity 16, same LIFO bucket) alive so the
            // next 12-child container pops `parent`'s exact capacity-12 buffer from `EL_POOL`.
            drop(parent);

            let mut reused = col().w_full();
            for i in 0..12 {
                push_child_hinted(&mut reused, el().key(format!("r{i}")), 12 - i);
                assert_eq!(reused.children.as_ptr().addr(), first_ptr);
            }
            assert_eq!(reused.children.len(), 12);
            assert_eq!(reused.children.capacity(), 12);
            for (i, c) in reused.children.iter().enumerate() {
                assert_eq!(c.key_ref(), Some(format!("r{i}").as_str()));
            }
            drop(baseline);

            // Zero-capacity reservation is a no-op; single-child containers stay on `push_child`.
            let mut empty = col().w_full();
            empty.reserve_children_pooled(0);
            assert_eq!(empty.children.capacity(), 0);

            let mut single = col().w_full();
            push_child_hinted(&mut single, el().key("only"), 1);
            assert_eq!(single.children.len(), 1);
            assert_eq!(single.children[0].key_ref(), Some("only"));
        })
        .join()
        .unwrap();
    }

    #[test]
    fn blocks_quotes_and_lists_pre_size_columns_and_preserve_order() {
        std::thread::spawn(|| {
            let style = MarkdownStyle::neutral(false);

            let empty = Markdown::new("").render(&style);
            assert!(empty.children.is_empty());
            assert_eq!(empty.children.capacity(), 0);

            let open_fence = Markdown::new("```\n").streaming(true).streaming_motion(false).render(&style);
            assert!(open_fence.children.is_empty());
            assert_eq!(open_fence.children.capacity(), 0);

            let mut src = String::new();
            for i in 0..8 {
                src.push_str(&format!("Paragraph {i}\n\n"));
            }
            for i in 0..6 {
                src.push_str(&format!("> Quote {i}\n>\n"));
            }
            src.push('\n');
            for i in 0..10 {
                src.push_str(&format!("- Item {i}\n"));
            }

            let root = Markdown::new(&src).render(&style);
            assert_eq!(root.children.len(), 10);
            assert!(root.children.capacity() >= 10);
            for (i, block) in root.children.iter().enumerate() {
                assert_eq!(block.key_ref(), Some(format!("b{i}").as_str()));
            }

            let quote_body = &root.children[8].children[1];
            assert_eq!(quote_body.children.len(), 6);
            assert!(quote_body.children.capacity() >= 6);
            for (i, block) in quote_body.children.iter().enumerate() {
                assert_eq!(block.key_ref(), Some(format!("b{i}").as_str()));
            }

            let list = &root.children[9];
            assert_eq!(list.children.len(), 10);
            assert!(list.children.capacity() >= 10);
            for (i, item) in list.children.iter().enumerate() {
                assert_eq!(item.key_ref(), Some(format!("i{i}").as_str()));
            }
        })
        .join()
        .unwrap();
    }

    #[test]
    fn settled_list_item_digest_and_single_leaf_body_preserve_parity() {
        use std::collections::HashSet;
        use std::rc::Rc;

        use rune::Direction;

        use crate::markdown::parser::parse_doc_with;
        use crate::markdown::{Block, BlockMap, Dialect, TaskState, bidi, memo, plain, render};

        use super::RenderFrame;

        let src = "- alpha `code`\n- beta\n";
        let (blocks, sources, tasks, _, _, maps) = parse_doc_with(src, Dialect::default());
        let Block::List { items, .. } = &blocks[0] else { panic!("expected list") };
        let item_maps = match &maps[0] {
            BlockMap::List(ms) => ms.as_slice(),
            _ => &[],
        };
        let pb = memo::precompute_block(&blocks[0], maps.first());
        let ipre = pb.items().first();
        let imap = item_maps.first().map_or(&[][..], Vec::as_slice);
        let md = Markdown::new(src);
        let style = MarkdownStyle::neutral(true);
        let r = render::test_renderer(&md, &style, Rc::new(sources), Rc::new(tasks));

        let digest_of = |k: usize, gap: f32, indent: f32, dir: Option<Direction>, start: Option<u64>, task: Option<TaskState>, sz: Option<usize>| {
            r.settled_list_item_digest(&items[0], ipre, imap, (0, 0), (1, 0), k, gap, indent, dir, start, task, sz)
                .expect("settled list item digest")
        };
        let base_outside = digest_of(0, 4.0, 16.0, None, None, None, None);
        memo::with_renderer(&r, || {
            let base = digest_of(0, 4.0, 16.0, None, None, None, None);
            assert_eq!(base, base_outside);
            let variants = [
                base,
                digest_of(1, 4.0, 16.0, None, None, None, None),
                digest_of(0, 6.0, 16.0, None, None, None, None),
                digest_of(0, 4.0, 20.0, None, None, None, None),
                digest_of(0, 4.0, 16.0, Some(Direction::Ltr), None, None, None),
                digest_of(0, 4.0, 16.0, Some(Direction::Rtl), None, None, None),
                digest_of(0, 4.0, 16.0, None, Some(0), None, None),
                digest_of(0, 4.0, 16.0, None, Some(1), None, None),
                digest_of(0, 4.0, 16.0, None, None, Some(TaskState::Open), None),
                digest_of(0, 4.0, 16.0, None, None, Some(TaskState::Done), None),
                digest_of(0, 4.0, 16.0, None, None, None, Some(0)),
                digest_of(0, 4.0, 16.0, None, None, None, Some(2)),
            ];
            let unique: HashSet<_> = variants.into_iter().collect();
            assert_eq!(unique.len(), 12);
        });

        let dirs = bidi::Dirs::new(&blocks);
        let mut qpc_fast = plain::QuotePlainCache::default();
        let mut qpc_slow = plain::QuotePlainCache::default();
        let fast = r.render_settled_item_body(&items[0], ipre, imap, &dirs, &mut qpc_fast);
        let slow = r.run_frames(
            vec![RenderFrame::blocks(&items[0], ipre.map(|p| &*p.inner), imap, false, true, false, false, col().w_full())],
            &dirs,
            &mut qpc_slow,
            None,
        );
        assert_eq!(fast.children.len(), slow.children.len());
        assert_eq!(fast.children[0].key_ref(), slow.children[0].key_ref());
        let ft = fast.children[0].text.as_deref().expect("fast item text");
        let st = slow.children[0].text.as_deref().expect("slow item text");
        assert_eq!(ft.content.as_str(), st.content.as_str());
        assert_eq!(&*ft.spans, &*st.spans);
        assert_eq!(ft.dir(), st.dir());
    }
}
