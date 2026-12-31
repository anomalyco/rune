//! Iterative block and container rendering: top-level blocks, block quotes, lists, tasks, and
//! leaf block dispatch.

mod copy;
mod details;
mod estimate;
mod list_chunks;
mod stack;
mod window;

use super::super::*;
use super::chunks::{BlockCursor, ChunkIndex};
use super::{Renderer, collapsed_bottom, collapsed_top, rendered_keys};
use stack::RenderFrame;
#[cfg(test)]
pub(in crate::markdown) use estimate::{estimate_top_block_height, style_estimates_digest};
pub(crate) use window::WINDOW_BLOCKS_MIN;
pub(in crate::markdown) use window::math;

impl Renderer<'_> {
    /// `blocks` in a column, spaced by their collapsed margins. A heading's bottom margin alone
    /// sets the gap under it (CSS's `h2 + p { margin-top: 0 }`). In a list item (`in_item`) the
    /// first paragraph has no margins, a later one 8 above, and a nested list 4 above and below,
    /// as a web page spaces an `li`'s children.
    #[cfg(test)]
    pub(in crate::markdown) fn blocks_with_dirs(
        &self,
        blocks: &[Block],
        pre: Option<&[Rc<memo::PreBlock>]>,
        maps: &[BlockMap],
        keys: &[String],
        top_level: bool,
        dirs: &bidi::Dirs,
    ) -> El {
        self.blocks_with_chunks(blocks, pre, None, maps, &[], keys, top_level, dirs, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::markdown) fn blocks_with_chunks(
        &self,
        blocks: &[Block],
        pre: Option<&[Rc<memo::PreBlock>]>,
        chunks: Option<&ChunkIndex>,
        maps: &[BlockMap],
        starts: &[usize],
        keys: &[String],
        top_level: bool,
        dirs: &bidi::Dirs,
        copy_src: Option<Rc<CopySourceOwner>>,
    ) -> El {
        if top_level && ((self.windowed && blocks.len() > WINDOW_BLOCKS_MIN) || self.on_visible_blocks.is_some()) {
            return self.windowed_top_level_blocks(blocks, pre, chunks, maps, starts, keys, copy_src);
        }
        if top_level
            && keys.is_empty()
            && let (Some(pre), Some(chunks)) = (pre, chunks)
            && pre.len() == blocks.len()
        {
            return self.chunked_top_level_blocks(blocks, pre, maps, dirs, chunks);
        }
        let mut quote_plain_cache = plain::QuotePlainCache::default();
        let names = if keys.is_empty() { Vec::new() } else { rendered_keys(blocks.len(), keys) };
        self.run_frames(
            vec![RenderFrame::Blocks {
                blocks,
                pre,
                maps,
                names,
                base_idx: 0,
                top_level,
                trailing_end: top_level,
                trailing_row: top_level,
                in_item: false,
                open_tail: self.streaming || self.reveal_lines.is_some() || self.settled_greedy_tail,
                allow_memo: self.allow_inner_memo,
                idx: 0,
                prev_mb: 0.0,
                after_heading: false,
                last_dir: if top_level { self.tentative } else { None },
                col: col().w_full(),
                pending: None,
            }],
            dirs,
            &mut quote_plain_cache,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_top_range(&self, blocks: &[Block], pre: &[Rc<memo::PreBlock>], maps: &[BlockMap], dirs: &bidi::Dirs, qpc: &mut plain::QuotePlainCache, range: Range<usize>, allow_memo: bool, is_final: bool, cursor: &mut BlockCursor) -> El {
        let map_slice = maps.get(range.start..range.end.min(maps.len())).unwrap_or(&[]);
        let frame = RenderFrame::Blocks {
            blocks: &blocks[range.clone()], pre: Some(&pre[range.clone()]), maps: map_slice,
            names: Vec::new(), base_idx: range.start, top_level: true, trailing_end: is_final,
            trailing_row: false, in_item: false, open_tail: is_final && (self.streaming || self.reveal_lines.is_some() || self.settled_greedy_tail),
            allow_memo, idx: 0, prev_mb: cursor.prev_mb, after_heading: cursor.after_heading,
            last_dir: cursor.last_dir, col: col().w_full(), pending: None,
        };
        self.run_frames(vec![frame], dirs, qpc, Some(cursor))
    }

    pub(super) fn append_unattached_trailing(&self, done: El, done_blocks: &[Block]) -> El {
        let Some((_, trailing_child)) = self.trailing_last_line.borrow_mut().take() else { return done };
        let mt = if done_blocks.is_empty() { 0.0 } else { 4.0 };
        let cap = done_blocks.last().is_some_and(|b| caps_top_level_block(b, self.s));
        done.child(cap_prose_width(row().w_full().justify_end().child(trailing_child), self.s, cap, done_blocks.last().is_some_and(is_prose_block)).mt(mt))
    }

    #[allow(clippy::too_many_arguments)]
    fn task_item_body(&self, (k, set_size): (usize, Option<usize>), indent: f32, item: &[Block], item_body: El, item_idx: usize, state: TaskState) -> El {
        let t = &self.s.task;
        let interactive = self.on_task.is_some() && !self.tasks_read_only;
        let checked = state == TaskState::Done;
        let active = (state == TaskState::Active).then(|| self.s.task_active_look());
        let (fill, border) = match (state, active) {
            (TaskState::Done, _) => (t.fill_on, t.border_on),
            (_, Some(a)) => (a.fill, a.border),
            _ => (t.fill_off, t.border_off),
        };
        let mark = match active {
            Some(a) => active_mark(a, t.size).key("active"),
            None => icon(t.check, t.size * 0.625).key("mark").color(t.mark).opacity(if checked { 1.0 } else { 0.0 }),
        };
        let (ml, mr) = self.s.task_margins(indent);
        let control = el()
            .key("control")
            .role("checkbox")
            .label(item_label(item))
            .size(t.size, t.size)
            .ml(ml)
            .mr(mr)
            .mt(t.top.unwrap_or(((self.s.list_body().line_height - t.size) * 0.5).max(0.0)))
            .center()
            .radius(t.radius)
            .fill(fill)
            .border(1.0, border)
            .token_motion(t.motion)
            .focus_ring(1.0, 0.0, t.focus_ring)
            .child(mark.a11y_hidden());
        let mut control = if active.is_some() {
            control.checked_mixed().description_static("In progress")
        } else {
            control.checked(checked)
        }
        .read_only(!interactive)
        .focus_selected(checked)
        .focusable(interactive);
        if interactive {
            control = control.hover(t.hover);
            if let Some((enter, exit)) = t.hover_motion {
                control = control.token_hover_motion(enter, exit);
            }
        }
        let task_handler = self
            .on_task
            .as_ref()
            .filter(|_| !self.tasks_read_only)
            .map(|on_task| (on_task, self.current_block_key.borrow().clone()));
        if let Some((on_task, block_key)) = &task_handler {
            // An open or in-progress box checks; a checked one unchecks.
            control = on_task(
                control.cursor(Cursor::Pointer),
                block_key.clone(),
                item_idx,
                !checked,
            );
        }
        let mut r = row()
            .key(format!("i{k}"))
            .role("listitem")
            .w_full()
            .child(control)
            .child(item_body.shrink());
        if let Some(sz) = set_size {
            r = r.position_in_set(k + 1, sz);
        }
        if let Some((on_task, block_key)) = task_handler {
            // Keep the full-row pointer hit target on the listitem while keeping `role("checkbox")`
            // and keyboard focus solely on `control`. `Action::Press` runs only on the single
            // topmost primary target, so clicking `control`, an inline link, or a nested task item
            // never double-toggles or bubbles into the enclosing row.
            r = on_task(r.cursor(Cursor::Pointer), block_key, item_idx, !checked);
        }
        r
    }

    fn list_marker(&self, number: Option<u64>, indent: f32, space: &mut Option<f32>) -> El {
        let s = &self.s;
        let body = s.list_body();
        let color = if number.is_some() { s.list_number_color } else { s.list_bullet_color }.unwrap_or(s.muted);
        let depth = (self.flow.get().lists as usize).saturating_sub(1).min(2);
        let shape = s.list_marker_shapes[depth];
        if number.is_none() && s.list_outside {
            let glyph = el().outside_list_disc(body);
            let glyph = match shape {
                ListMarker::Disc => glyph.fill(color),
                ListMarker::Circle => glyph.border(1.0, color),
                ListMarker::Square => glyph.radius(0.0).fill(color),
            };
            el().w(indent).h(body.line_px()).child(glyph)
        } else {
            let words = number.map_or_else(
                || match shape {
                    ListMarker::Disc => "•",
                    ListMarker::Circle => "◦",
                    ListMarker::Square => "▪",
                }.into(),
                |num| format!("{num}."),
            );
            // CSS Lists Level 3 / Blink UA stylesheet sets `::marker { font-variant-numeric: tabular-nums; }`
            // so `1.` aligns with `2.` and `3.`.
            let font = if number.is_some() { TextStyle { features: table::with_tnum(body.features), ..body } } else { body };
            let marker = text(words).font(font).color(color).exact_lines().w(indent);
            if s.list_outside {
                let sp = *space.get_or_insert_with(|| s.list_marker_space());
                marker.align(Align::End).pr(sp)
            } else {
                marker.align(Align::Center)
            }
        }
    }

    pub(super) fn leaf_block(&self, b: &Block, pre: Option<&memo::PreBlock>, map: &BlockMap, top_level: bool, open_tail: bool, block_key: &str) -> El {
        let s = &self.s;
        if open_tail && (self.streaming || self.settled_greedy_tail) && !matches!(b, Block::Para(_)) {
            super::inline::clear_streamed_greedy_doc(self.doc_id);
        }
        // The width a code block, diagram or equation actually gets: the text width, less the
        // prose measure where a block is capped by it (or from the centred measure's start edge to
        // the column's end for a nested wide block under `prose_center_wide_blocks`).
        let eff_w = if !top_level && s.wide_blocks_active() && is_wide_nested_block(b) {
            s.text_width.map(|w| s.nested_wide_column_width(w))
        } else {
            let cap_w = if (top_level || s.wide_blocks_active()) && !is_prose_block(b) {
                s.prose_width
            } else {
                s.prose_cap()
            };
            let cap_w = cap_w.filter(|_| !top_level || caps_top_level_block(b, s));
            match (s.text_width, cap_w) {
                (Some(w), Some(pw)) => Some(w.min(pw)),
                (w, pw) => w.or(pw),
            }
        };
        if let (Block::Para(inl), BlockMap::DeepTail { lines, map: tail_map }) = (b, map) {
            return self.deep_tail(inl, *lines as usize, tail_map);
        }
        let inl_map = match map {
            BlockMap::Inline(m) => Some(m),
            _ => None,
        };
        let code_map = match map {
            BlockMap::Code(m) | BlockMap::Diff { map: m, .. } => Some(m),
            _ => None,
        };
        match b {
            Block::Para(inl) => {
                let flow = self.flow.get();
                let font = if flow.lists > 0 { s.list_body() } else { s.body };
                self.para(InlineBlockKind::Paragraph, inl, inl_map, font, flow.ink.unwrap_or(s.text), self.para_justify(open_tail, block_key, inl_map, &inl.text))
            }
            Block::Heading(l, inl) => {
                let idx = (*l as usize).clamp(1, 6) - 1;
                let mut h = self
                    .para(
                        InlineBlockKind::Heading(*l),
                        inl,
                        inl_map,
                        s.headings[idx],
                        s.heading_ink(*l),
                        super::inline::ParaJustify::Ragged,
                    )
                    .role("heading")
                    .level(u32::from(l.saturating_add(self.heading_level_offset).min(6)));
                if let Some((color, pad)) = s.heading_rule[idx] {
                    h = h.pb(pad).border_sides([0.0, 0.0, 1.0, 0.0], color).border_layout();
                }
                h
            }
            Block::Code(code) => {
                let n = self.next_source.get();
                self.next_source.set(n + 1);
                let source = self.source_at(n).filter(|src| src.len == code.len());
                let open = source.is_some_and(|s| s.open);
                let lang = source.and_then(|s| s.lang.as_deref());
                let ink = self.flow.get().ink.unwrap_or(self.s.text);
                let avail = eff_w.map(|w| (w - self.flow.get().inset).max(0.0));
                if let Some(lang) = lang {
                    let ctx = FenceContext {
                        language: lang,
                        style: self.s,
                        ink,
                        available_width: avail,
                        streaming: self.streaming,
                        streaming_motion: self.has_streaming_motion(),
                        open,
                        scroll_wide: self.scroll_wide,
                        index: n,
                    };
                    if let Some(rendered) = self.renderers.as_ref().and_then(|r| r.render_code_fence(lang, code, &ctx)) {
                        if let Some(el) = rendered {
                            return el;
                        }
                    } else if let Some(global_fn) = renderers::global_code_renderer(lang, open) {
                        if let Some(el) = global_fn(code, &ctx) {
                            return el;
                        }
                    } else {
                        #[cfg(feature = "math")]
                        if !open && crate::math::is_math_fence(Some(lang)) {
                            if let crate::math::MathStatus::Ready(rendered) =
                                crate::math::poll_or_enqueue(code, self.s.body.size, ink, self.s.math_scale)
                            {
                                if self.allow_inner_memo {
                                    let digest = self.settled_math_card_digest(code, ink, avail, rendered.id);
                                    return rune::memo::cached(digest, || {
                                        memo::note_block_build();
                                        crate::math::view(code, &rendered, self.s.wide_fade, avail, self.scroll_wide)
                                    });
                                }
                                return crate::math::view(code, &rendered, self.s.wide_fade, avail, self.scroll_wide);
                            }
                        }
                        if let Some(placeholder) = self
                            .renderers
                            .as_ref()
                            .and_then(|r| r.render_code_placeholder(lang, code, &ctx))
                            .or_else(|| renderers::global_code_placeholder(lang).and_then(|f| f(code, &ctx)))
                        {
                            return placeholder;
                        }
                    }
                }
                let wrapped = self.wraps_code(n, code);
                // Cache only the unkeyed, unwrapped card; `"card"` and any outer language group
                // attach outside `memo::cached`, and `inline_lang` separates the `scroll_wide`
                // inline-group card from a bare framed card.
                let cached_card = |inline_lang: bool| {
                    match self
                        .allow_inner_memo
                        .then(|| {
                            self.settled_code_card_digest(
                                code,
                                pre.map(|p| p.digest),
                                source,
                                code_map,
                                wrapped,
                                inline_lang,
                            )
                        })
                        .flatten()
                    {
                        Some(digest) => rune::memo::cached(digest, || {
                            memo::note_block_build();
                            self.code_card(code, source, code_map, wrapped, inline_lang)
                        }),
                        None => self.code_card(code, source, code_map, wrapped, inline_lang),
                    }
                };
                match self.code_frame.as_ref().and_then(|w| w.frame.as_ref()) {
                    Some(f) => super::code::wrap_code_lang(
                        f(cached_card(false).key("card"), &CodeFrame {
                            index: n,
                            source: code,
                            language: source.and_then(|s| s.lang.as_deref()),
                            open: source.is_some_and(|s| s.open),
                            wrapped,
                            digest: pre.map(|p| p.digest),
                            stream: self
                                .verified_stream
                                .filter(|_| {
                                    top_level
                                        && self.flow.get().lists == 0
                                        && !self.flow.get().quoted
                                        && source.is_some_and(|s| s.verbatim)
                                        && !code.is_empty()
                                })
                                .and_then(|stream| match code_map.map(|m| (m.0.as_slice(), m.1.is_empty())) {
                                    Some(([e], true))
                                        if e.out_start == 0
                                            && e.out_end as usize == code.len()
                                            && e.src_len() == e.out_len() =>
                                    {
                                        Some(stream.at(e.src_start))
                                    }
                                    _ => None,
                                }),
                            font: self.s.code_block,
                            text_width: eff_w,
                            inset: self.flow.get().inset,
                            pad_x: self.s.code_block_pad[0],
                        }),
                        source,
                    )
                    .dir(rune::Direction::Ltr),
                    None if self.code_frame.as_ref().is_some_and(|w| w.wrap.is_some()) => {
                        let inline_lang = self.scroll_wide && super::code::code_lang(source).is_some();
                        let card = cached_card(inline_lang);
                        if inline_lang { card } else { super::code::wrap_code_lang(card, source) }
                    }
                    None => self.code(code, source, code_map, wrapped),
                }
            }
            Block::Diff(src) => {
                let n = self.next_diff.get();
                self.next_diff.set(n + 1);
                let open = matches!(map, BlockMap::Diff { open: true, .. });
                match &self.diff_frame {
                    Some(f) => {
                        let card = match self
                            .allow_inner_memo
                            .then(|| self.settled_diff_card_digest(src, pre.map(|p| p.digest), open, code_map))
                            .flatten()
                        {
                            Some(digest) => rune::memo::cached(digest, || {
                                memo::note_block_build();
                                self.diff(src, open, code_map).key("card")
                            }),
                            None => self.diff(src, open, code_map).key("card"),
                        };
                        f(card, &DiffFrame { index: n, source: src, open }).dir(rune::Direction::Ltr)
                    }
                    None => self.diff(src, open, code_map),
                }
            }
            Block::Mermaid(src) => {
                let n = self.next_source.get();
                self.next_source.set(n + 1);
                let avail = eff_w.map(|w| (w - self.flow.get().inset).max(0.0));
                self.mermaid(src, self.source_at(n).filter(|s| s.len == src.len()), code_map, n, avail)
            }
            Block::Table(t) => {
                let (head_maps, row_maps) = match map {
                    BlockMap::Table(tm) => (tm.head.as_slice(), tm.rows.as_slice()),
                    _ => (&[][..], &[][..]),
                };
                bidi::directed(self.table(t, pre, head_maps, row_maps, top_level), pre.map_or_else(|| bidi::table_dir(t), |pb| pb.dir))
            }
            Block::Image { src, alt, title } => {
                let img = self.image(src, alt, title);
                if top_level && s.prose_center && s.prose_center_wide_blocks && s.prose_width.is_some() {
                    img.self_center()
                } else {
                    img
                }
            }
            Block::Rule if s.rule.a <= 0.0 => el().w_full().h(0.0),
            Block::Rule => el().role("separator").w_full().h(0.5).fill(s.rule),
            Block::List { .. } | Block::Quote(_) => unreachable!(),
        }
    }
}

fn list_real_count(n: usize, item_maps: &[Vec<BlockMap>]) -> usize {
    n - usize::from(n > 0 && matches!(item_maps.last().map(Vec::as_slice), Some([BlockMap::DeepTail { .. }])))
}

fn list_container(start: Option<u64>) -> El {
    let c = col().role("list").w_full();
    match start {
        Some(n) => c.list_start(n),
        None => c,
    }
}

pub(super) fn is_prose_block(b: &Block) -> bool {
    matches!(b, Block::Para(_) | Block::Heading(..) | Block::List { .. } | Block::Quote(_))
}

/// Whether a top-level block `b` is capped at `s.prose_width`.
pub(super) fn caps_top_level_block(b: &Block, s: &MarkdownStyle) -> bool {
    is_prose_block(b) || (s.prose_center && !s.prose_center_wide_blocks && !matches!(b, Block::Table(_)))
}

/// Whether a block inside a list or quote runs past `prose_width` to the end of the column under
/// `prose_center_wide_blocks`.
#[inline]
pub(super) fn is_wide_nested_block(b: &Block) -> bool {
    matches!(b, Block::Image { .. } | Block::Table(_) | Block::Mermaid(_))
}

/// Whether `root` contains any image, table or diagram, using `pre` in `O(1)` when available and
/// an explicit stack otherwise.
fn contains_wide_nested_block(root: &Block, pre: Option<&memo::PreBlock>) -> bool {
    if let Some(p) = pre {
        return p.has_table() || (p.flags & (memo::HAS_IMAGE | memo::HAS_MERMAID)) != 0;
    }
    let mut stack = vec![root];
    while let Some(b) = stack.pop() {
        if is_wide_nested_block(b) {
            return true;
        }
        match b {
            Block::Quote(inner) => stack.extend(inner.iter()),
            Block::List { items, .. } => {
                for item in items {
                    stack.extend(item.iter());
                }
            }
            _ => {}
        }
    }
    false
}

/// How a rendered block is constrained against [`MarkdownStyle::prose_width`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::markdown) enum ProseCap {
    /// No extra width cap.
    None,
    /// Top-level block capped at `prose_width` (and centred under `prose_center`). When `text` is
    /// true, `prose_text_width` narrows it further from the start edge.
    Top { text: bool },
    /// Top-level list or quote under `prose_center_wide_blocks` holding an image, table or
    /// diagram: starts at the centred `prose_width`'s start edge and runs to the column's end,
    /// while its nested text and code cap themselves.
    TopOpenEnd,
    /// Nested leaf block inside a list or quote under `prose_center_wide_blocks`, capped at
    /// `f32::from_bits(bits)` from its own indent.
    Nested(u32),
}

/// Width constraint for `b` at `top_level` (or nested at accumulated `inset`).
pub(super) fn block_cap(
    b: &Block,
    pre: Option<&memo::PreBlock>,
    s: &MarkdownStyle,
    top_level: bool,
    inset: f32,
) -> ProseCap {
    if top_level {
        if !caps_top_level_block(b, s) {
            return ProseCap::None;
        }
        if s.wide_blocks_active() && matches!(b, Block::List { .. } | Block::Quote(_)) {
            return if contains_wide_nested_block(b, pre) {
                ProseCap::TopOpenEnd
            } else {
                ProseCap::Top { text: false }
            };
        }
        return ProseCap::Top { text: is_prose_block(b) };
    }
    if !s.wide_blocks_active() || is_wide_nested_block(b) || matches!(b, Block::List { .. } | Block::Quote(_)) {
        return ProseCap::None;
    }
    let base = if is_prose_block(b) { s.prose_cap() } else { s.prose_width };
    match base {
        Some(w) => ProseCap::Nested((w - inset).max(0.0).to_bits()),
        None => ProseCap::None,
    }
}

impl MarkdownStyle {
    /// The width prose wraps at: `prose_width`, or under `prose_center` a narrower `prose_text_width`.
    pub(in crate::markdown) fn prose_cap(&self) -> Option<f32> {
        let text = self.prose_text_width.filter(|_| self.prose_center);
        self.prose_width.map(|w| text.map_or(w, |t| t.min(w)))
    }

    /// Whether [`Self::prose_center_wide_blocks`] is active (requires `prose_center` and `prose_width`).
    #[inline]
    pub(in crate::markdown) fn wide_blocks_active(&self) -> bool {
        self.prose_center && self.prose_center_wide_blocks && self.prose_width.is_some()
    }

    /// Width from a nested container's start edge to the end of its available span inside a
    /// `col_w` column: under `prose_center_wide_blocks`, from the centred `prose_width`'s start
    /// edge to the column's end; otherwise capped at [`Self::prose_cap`].
    #[inline]
    pub(in crate::markdown) fn nested_wide_column_width(&self, col_w: f32) -> f32 {
        match self.prose_width.filter(|_| self.prose_center && self.prose_center_wide_blocks) {
            Some(pw) => col_w - ((col_w - pw) * 0.5).max(0.0),
            None => self.prose_cap().map_or(col_w, |pw| pw.min(col_w)),
        }
    }
}

/// Caps a `capped` top-level block at the style's prose width. `prose` is whether it is a prose
/// block, which `prose_text_width` narrows further from the start edge.
pub(super) fn cap_prose_width(el: El, s: &MarkdownStyle, capped: bool, prose: bool) -> El {
    let Some(w) = s.prose_width.filter(|_| capped) else { return el };
    if !s.prose_center {
        return el.max_w(w);
    }
    match s.prose_cap().filter(|t| prose && *t < w) {
        Some(t) => col().w_full().max_w(w).self_center().child(el.max_w(t)),
        None => el.max_w(w).self_center(),
    }
}

/// Clips a paragraph or heading containing inline math horizontally to its own box while leaving
/// vertical bounds open for ascenders, descenders, and raster bleed, so an oversized single-bitmap
/// formula cannot paint past the enclosing column or message bubble.
#[inline]
pub(super) fn clip_inline_math(b: &Block, el: El) -> El {
    let has_math = match b {
        Block::Para(inl) | Block::Heading(_, inl) => inl.spans.iter().any(|&(_, _, st)| st == Style::Math),
        _ => false,
    };
    if has_math { col().w_full().min_w(0.0).clip_x().child(el) } else { el }
}

/// Applies `cap` to a rendered block `drawn`.
pub(super) fn apply_prose_cap(
    drawn: El,
    s: &MarkdownStyle,
    cap: ProseCap,
    dir: Option<rune::Direction>,
) -> El {
    match cap {
        ProseCap::None => drawn,
        ProseCap::Top { text } => cap_prose_width(drawn, s, true, text),
        ProseCap::TopOpenEnd => {
            let Some(w) = s.prose_width else { return drawn };
            // Keep the block as child `#0` inside `row_reverse` so `#0/` wrapper stripping in
            // `source_copy` and windowed copy still resolves list and quote items. Pairing
            // `flex: 1 1 w` with a `flex: 1 1 0` spacer gives the spacer `max(0, (col - w) / 2)`
            // on the start edge and lets the block fill to the end edge (including in RTL).
            let r = rune::row_reverse()
                .w_full()
                .child(col().grow(1.0).flex_basis(w).min_w(0.0).child(drawn))
                .child(el().grow(1.0).min_w(0.0).a11y_hidden());
            bidi::directed(r, dir)
        }
        ProseCap::Nested(bits) => drawn.max_w(f32::from_bits(bits)),
    }
}

pub(super) fn list_item_gap(s: &MarkdownStyle, items: &[Vec<Block>], k: usize) -> f32 {
    if k == 0 {
        return 0.0;
    }
    let prev_edge = items[k - 1].last().map_or(0.0, |l| collapsed_bottom(l, s, items[k - 1].len() - 1, true));
    let cur_edge = items[k].first().map_or(0.0, |f| collapsed_top(f, s, 0, true));
    s.list_gap.max(prev_edge).max(cur_edge)
}

fn item_label(blocks: &[Block]) -> String {
    let mut out = String::new();
    for b in blocks {
        let text = match b {
            Block::Para(inl) | Block::Heading(_, inl) => unpadded_cow(&inl.text),
            Block::Code(s) | Block::Diff(s) | Block::Mermaid(s) if out.is_empty() => {
                std::borrow::Cow::Borrowed(s.as_str())
            }
            Block::Image { alt, .. } => std::borrow::Cow::Borrowed(alt.as_str()),
            _ => continue,
        };
        if !text.trim().is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&text);
        }
    }
    if out.is_empty() {
        return String::from("Task");
    }
    out
}
