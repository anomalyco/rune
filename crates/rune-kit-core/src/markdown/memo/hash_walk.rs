//! Iterative [`Block`] and [`BlockMap`] memo digest walkers on [`Renderer`].

use std::hash::{Hash, Hasher};
use std::rc::Rc;

use super::super::link_icon;
use super::super::parser::{BlockMap, Source, SpanMap};
use super::super::render::{Flow, Lead, Renderer};
use super::super::style::hash::f32_bits;
use super::super::{Align, Block, Color, Family, Inline, Span, Style, TaskState, TextStyle};
use super::{
    HAS_CODE, HAS_DIFF, HAS_IMAGE, HAS_INLINE_CODE, HAS_MATH, HAS_MERMAID, HAS_OPEN_TABLE, HAS_QUOTE, HashFmt,
    PairHasher, PreBlock, PreItem, PreRow, hash_align, list_item_maps, quote_child_maps,
};

/// Writes `N` (`<= 8`) packed `u64` words into `h` as a single contiguous `write` call.
#[inline(always)]
pub(in crate::markdown) fn write_u64s<const N: usize>(words: [u64; N], h: &mut PairHasher) {
    const { assert!(N <= 8) };
    let mut buf = [0u8; 64];
    for (chunk, word) in buf.chunks_exact_mut(8).zip(words) {
        chunk.copy_from_slice(&word.to_ne_bytes());
    }
    h.write(&buf[..N * 8]);
}

#[inline(always)]
fn dir_bits(dir: Option<rune::Direction>) -> u64 {
    match dir {
        None => 0,
        Some(rune::Direction::Ltr) => 1,
        Some(rune::Direction::Rtl) => 2,
        Some(rune::Direction::Auto) => 3,
    }
}

/// Compiler-checked destructuring of every [`Span`] field.
fn hash_span(sp: &Span, h: &mut impl Hasher) {
    let Span { start, end, weight, mono, size, color, bg, bg_pad, underline, italic } = *sp;
    (start, end, weight.map(f32::to_bits), mono, size.map(f32::to_bits), color, bg, bg_pad.to_bits(), underline, italic).hash(h);
}

fn hash_flow(f: Flow, h: &mut PairHasher) {
    let Flow { lists, ink, inset, cols, lead, quoted } = f;
    let lead_tag: u64 = match lead {
        None => 0,
        Some((_, Lead::Bullet, _)) => 1,
        Some((_, Lead::Number(_), _)) => 2,
        Some((_, Lead::Task(TaskState::Open), _)) => 3,
        Some((_, Lead::Task(TaskState::Active), _)) => 4,
        Some((_, Lead::Task(TaskState::Done), _)) => 5,
    };
    let before: u64 = lead.map_or(0, |(_, _, b)| u64::from(b));
    let w0 = u64::from(lists) | (u64::from(inset.to_bits()) << 32);
    let w1 = u64::from(quoted) | (u64::from(ink.is_some()) << 1) | (lead_tag << 2) | (before << 5);
    write_u64s([w0, w1, cols as u64], h);
    if let Some(c) = ink {
        c.hash(h);
    }
    if let Some((lead_cols, kind, _)) = lead {
        match kind {
            Lead::Number(n) => write_u64s([lead_cols as u64, n], h),
            Lead::Bullet | Lead::Task(_) => h.write_u64(lead_cols as u64),
        }
    }
}

fn hash_span_map(m: &SpanMap, h: &mut impl Hasher) { m.0.hash(h); }
fn hash_span_maps(maps: &[SpanMap], h: &mut impl Hasher) { maps.len().hash(h); for m in maps { hash_span_map(m, h); } }

fn hash_block_map(root: &BlockMap, h: &mut impl Hasher) {
    enum Step<'a> { Map(&'a BlockMap), Len(usize) }
    let mut stack = vec![Step::Map(root)];
    while let Some(step) = stack.pop() {
        match step {
            Step::Len(n) => n.hash(h),
            Step::Map(m) => match m {
                BlockMap::Inline(s) => { 1u8.hash(h); hash_span_map(s, h); }
                BlockMap::Code(s) => { 2u8.hash(h); hash_span_map(s, h); }
                BlockMap::List(items) => {
                    (3u8, items.len()).hash(h);
                    for item in items.iter().rev() {
                        for b in item.iter().rev() { stack.push(Step::Map(b)); }
                        stack.push(Step::Len(item.len()));
                    }
                }
                BlockMap::Quote(inner) => {
                    (4u8, inner.len()).hash(h);
                    for b in inner.iter().rev() { stack.push(Step::Map(b)); }
                }
                BlockMap::Table(t) => {
                    5u8.hash(h);
                    hash_span_maps(&t.head, h);
                    t.rows.len().hash(h);
                    for row in &t.rows { hash_span_maps(row, h); }
                }
                BlockMap::DeepTail { lines, map } => { (6u8, *lines as usize).hash(h); hash_span_map(map, h); }
                BlockMap::Diff { open, map } => { (7u8, *open).hash(h); hash_span_map(map, h); }
                BlockMap::None => 0u8.hash(h),
            },
        }
    }
}

impl Renderer<'_> {
    #[inline]
    pub(in crate::markdown) fn block_reads_text_width(&self, flags: u8, has_table: bool) -> bool {
        has_table
            // `InlineTextCtx::style()` exposes `text_width` to memoizable `on_inline_text` hooks.
            || self.inline_text.is_some()
            || (flags & HAS_CODE != 0
                && (self.code_frame.as_ref().is_some_and(|w| w.frame.is_some())
                    || self.renderers.is_some()
                    || super::super::renderers::has_any_global_renderer()
                    || cfg!(feature = "math")))
            || (flags & HAS_MERMAID != 0
                && (self.renderers.is_some() || super::super::renderers::has_diagram_hook()))
    }

    pub(in crate::markdown) fn can_memo_flags(&self, flags: u8) -> bool {
        if flags & HAS_MATH != 0 { return false; }
        if flags & HAS_CODE != 0
            && (!self.highlighter.is_builtin()
                || self.renderers.as_ref().is_some_and(|r| r.has_code_or_math())
                || self.code_frame.as_ref().is_some_and(|w| (w.frame.is_some() && w.frame_key.is_none()) || (w.wrap.is_some() && w.wrap_key.is_none())))
        {
            return false;
        }
        if flags & HAS_MERMAID != 0 {
            if self.diagram_frame.is_some() && self.diagram_frame_key.is_none() { return false; }
            if self.renderers.as_ref().is_some_and(|r| r.has_diagram()) || super::super::renderers::has_diagram_hook() { return false; }
            if !self.highlighter.is_builtin() { return false; }
        }
        if flags & HAS_IMAGE != 0 && (self.images.is_some() || self.on_image.is_some()) { return false; }
        if flags & HAS_QUOTE != 0 && self.quote_frame.is_some() { return false; }
        if flags & HAS_DIFF != 0 && self.diff_frame.is_some() { return false; }
        if flags & HAS_OPEN_TABLE != 0 && self.streaming { return false; }
        true
    }

    pub(in crate::markdown) fn can_use_pre(&self, flags: u8, links: &[Rc<str>]) -> bool {
        self.emoji.is_none()
            && (self.code_link.is_none() || flags & HAS_INLINE_CODE == 0)
            && (self.link_targets.is_none() || links.is_empty())
            && (self.s.link_icon.is_none()
                || self.link_favicon.is_none()
                || self.link_keys.link_favicon.is_some()
                || flags & HAS_INLINE_CODE == 0
                || links.is_empty())
    }

    fn hash_link_url(&self, url: &str, allow_icon: bool, h: &mut PairHasher) {
        let pill_matched = if self.link_keys.link_pill.is_none()
            && let Some((pill, _)) = &self.link_pill
        {
            match pill(url) {
                None => {
                    0u8.hash(h);
                    false
                }
                Some((ps, px)) => {
                    1u8.hash(h);
                    std::fmt::write(&mut HashFmt(h), format_args!("{ps:?}")).ok();
                    match px {
                        None => 0u8.hash(h),
                        Some(px) => {
                            1u8.hash(h);
                            std::fmt::write(&mut HashFmt(h), format_args!("{px:?}")).ok();
                        }
                    }
                    true
                }
            }
        } else {
            false
        };
        if !pill_matched {
            if let Some(look) = &self.link_look {
                match look(url) {
                    None => 0u8.hash(h),
                    Some((sp, lp)) => { 1u8.hash(h); hash_span(&sp, h); std::fmt::write(&mut HashFmt(h), format_args!("{lp:?}")).ok(); }
                }
            }
            if let Some(ring) = &self.link_ring { ring(url).map(|(c, w)| (c, w.to_bits())).hash(h); }
        }
        if self.link_keys.link_help.is_none() && let Some((help, _)) = &self.link_help { help(url).hash(h); }
        if allow_icon
            && !pill_matched
            && self.link_keys.link_favicon.is_none()
            && self.s.link_icon.is_some()
            && let Some(host) = link_icon::link_host(url)
            && !host.eq_ignore_ascii_case("github.com")
            && let Some((fav, _)) = &self.link_favicon
        {
            match fav(url) {
                None => 0u8.hash(h),
                Some(px) => { 1u8.hash(h); std::fmt::write(&mut HashFmt(h), format_args!("{px:?}")).ok(); }
            }
        }
    }

    fn hash_pre_links(&self, links: &[Rc<str>], h: &mut PairHasher) {
        if links.is_empty() { return; }
        self.hash_link_keys(h);
        if self.has_unkeyed_link_url_callbacks() {
            for url in links { self.hash_link_url(url, true, h); }
        }
    }

    fn hash_pre_content(&self, digest: (u64, u64), flags: u8, has_table: bool, links: &[Rc<str>], h: &mut PairHasher) -> bool {
        if !self.can_memo_flags(flags) || !self.can_memo_links(!links.is_empty()) { return false; }
        digest.hash(h);
        if flags & HAS_CODE != 0 {
            let keys = self.code_frame.as_ref().map(|w| (w.frame_key, w.wrap_key));
            (self.wrap_code_default(), keys).hash(h);
        }
        if flags & HAS_MERMAID != 0 {
            (self.diagram_frame_key, super::super::renderers::diagram_generation()).hash(h);
            #[cfg(feature = "mermaid")]
            {
                let ready_gen = crate::mermaid::web_ready_generation();
                if ready_gen != 0 {
                    ready_gen.hash(h);
                }
            }
        }
        if self.block_reads_text_width(flags, has_table) {
            self.s.text_width.map(f32_bits).hash(h);
        }
        self.hash_pre_links(links, h);
        true
    }

    pub(in crate::markdown) fn hash_inline_direct(&self, inl: &Inline, h: &mut PairHasher) -> bool {
        if inl.spans.iter().any(|s| matches!(s.2, Style::Math)) { return false; }
        let (resolved, code_ranges) = self.resolve_links_with_code(inl);
        let has_links = !resolved.links.is_empty();
        if !self.can_memo_links(has_links) { return false; }
        (1u8, &*resolved).hash(h);
        self.hash_emoji(inl, h);
        if has_links {
            self.hash_link_keys(h);
            let per_url = self.has_unkeyed_link_url_callbacks();
            let code_spans = if per_url {
                link_icon::CodeSpans::from_inline(&resolved)
            } else {
                link_icon::CodeSpans::empty()
            };
            for (a, b, url) in &resolved.links {
                self.code_link_color_in(*a, *b, &code_ranges, &resolved.links).hash(h);
                if per_url {
                    self.hash_link_url(url, !code_spans.contains(*a, *b), h);
                }
            }
        }
        true
    }

    fn hash_block_direct(&self, root_b: &Block, root_map: Option<&BlockMap>, h: &mut PairHasher) -> bool {
        enum Step<'a> { Block(&'a Block, Option<&'a BlockMap>), Len(usize) }
        let mut stack = vec![Step::Block(root_b, root_map)];
        let mut reads_text_width = self.block_reads_text_width(0, false);
        while let Some(step) = stack.pop() {
            match step {
                Step::Len(n) => n.hash(h),
                Step::Block(b, map) => match (b, map) {
                    (Block::Para(inl), Some(BlockMap::DeepTail { lines, .. })) => (11u8, *lines as usize, &inl.text).hash(h),
                    (Block::Para(inl), _) => { 1u8.hash(h); if !self.hash_inline_direct(inl, h) { return false; } }
                    (Block::Heading(level, inl), _) => { (2u8, *level).hash(h); if !self.hash_inline_direct(inl, h) { return false; } }
                    (Block::Code(code), _) => {
                        if !self.can_memo_flags(HAS_CODE) { return false; }
                        reads_text_width |= self.block_reads_text_width(HAS_CODE, false);
                        let keys = self.code_frame.as_ref().map(|w| (w.frame_key, w.wrap_key));
                        (3u8, self.wrap_code_default(), keys, code).hash(h);
                    }
                    (Block::Diff(src), map_opt) => { if !self.can_memo_flags(HAS_DIFF) { return false; } let open = matches!(map_opt, Some(BlockMap::Diff { open: true, .. })); (4u8, open, src).hash(h); }
                    (Block::Mermaid(src), _) => {
                        if !self.can_memo_flags(HAS_MERMAID) { return false; }
                        reads_text_width |= self.block_reads_text_width(HAS_MERMAID, false);
                        (self.diagram_frame_key, super::super::renderers::diagram_generation()).hash(h);
                        #[cfg(feature = "mermaid")]
                        {
                            let ready_gen = crate::mermaid::web_ready_generation();
                            if ready_gen != 0 {
                                ready_gen.hash(h);
                            }
                        }
                        (5u8, src).hash(h);
                    }
                    (Block::Rule, _) => 6u8.hash(h),
                    (Block::Image { src, alt, title }, _) => { if !self.can_memo_flags(HAS_IMAGE) { return false; } (7u8, src, alt, title).hash(h); }
                    (Block::Quote(inner), map_opt) => {
                        if !self.can_memo_flags(HAS_QUOTE) { return false; }
                        let inner_maps = quote_child_maps(map_opt);
                        (8u8, inner.len()).hash(h);
                        for (i, c) in inner.iter().enumerate().rev() { stack.push(Step::Block(c, inner_maps.get(i))); }
                    }
                    (Block::List { start, items }, map_opt) => {
                        let item_maps = list_item_maps(map_opt);
                        (9u8, *start, items.len()).hash(h);
                        for (k, item) in items.iter().enumerate().rev() {
                            let imap = item_maps.get(k).map_or(&[][..], Vec::as_slice);
                            for (j, c) in item.iter().enumerate().rev() { stack.push(Step::Block(c, imap.get(j))); }
                            stack.push(Step::Len(item.len()));
                        }
                    }
                    (Block::Table(t), _) => {
                        if t.open && self.streaming { return false; }
                        reads_text_width = true;
                        (10u8, t.open, t.align.len(), t.head.len(), t.rows.len()).hash(h);
                        for a in &t.align { hash_align(*a, h); }
                        if !t.head.iter().all(|c| self.hash_inline_direct(c, h))
                            || !t.rows.iter().all(|row| { row.len().hash(h); row.iter().all(|c| self.hash_inline_direct(c, h)) })
                        {
                            return false;
                        }
                    }
                },
            }
        }
        if reads_text_width {
            self.s.text_width.map(f32_bits).hash(h);
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::markdown) fn settled_block_digest(
        &self, b: &Block, pre: Option<&PreBlock>, map: &BlockMap, key: &str, top: f32,
        dir: Option<rune::Direction>, cap_prose: bool, (src_at, src_n): (usize, usize), (task_at, task_n): (usize, usize),
    ) -> Option<(u64, u64)> {
        self.settled_common_digest(
            || {
                let mut h = self.block_hasher();
                let header = u64::from(top.to_bits()) | (dir_bits(dir) << 32) | (u64::from(cap_prose) << 34);
                h.write_u64(header);
                key.hash(&mut h);
                h
            },
            |h| match pre.filter(|p| self.can_use_pre(p.flags, p.links())) {
                Some(p) => self.hash_pre_content(p.digest, p.flags, p.has_table(), p.links(), h),
                None => self.hash_block_direct(b, Some(map), h),
            },
            |h| if !self.highlights.is_empty() { hash_block_map(map, h); },
            |_| {},
            (src_at, src_n),
            (task_at, task_n),
        )
    }

    pub(in crate::markdown) fn settled_item_digest(
        &self, item: &[Block], pre: Option<&PreItem>, imap: &[BlockMap],
        (src_at, src_n): (usize, usize), (task_at, task_n): (usize, usize),
        tail: impl FnOnce(&mut PairHasher),
    ) -> Option<(u64, u64)> {
        self.settled_common_digest(
            || self.item_hasher(),
            |h| match pre.filter(|p| self.can_use_pre(p.flags, p.links())) {
                Some(p) => self.hash_pre_content(p.digest, p.flags, p.has_table(), p.links(), h),
                None => {
                    item.len().hash(h);
                    item.iter().enumerate().all(|(j, b)| self.hash_block_direct(b, imap.get(j), h))
                }
            },
            |h| if !self.highlights.is_empty() { imap.len().hash(h); for m in imap { hash_block_map(m, h); } },
            tail,
            (src_at, src_n),
            (task_at, task_n),
        )
    }

    /// Hashes everything a settled block and a settled list item share: source/task guards,
    /// seeded hasher, content, flow, source language/colour, math-fence invalidation, task
    /// state, highlights, and an optional caller tail (so list items share one [`PairHasher`]).
    fn settled_common_digest<Seed, Content, Highlights, Tail>(
        &self, seed: Seed, content: Content, highlights: Highlights, tail: Tail,
        (src_at, src_n): (usize, usize), (task_at, task_n): (usize, usize),
    ) -> Option<(u64, u64)>
    where
        Seed: FnOnce() -> PairHasher,
        Content: FnOnce(&mut PairHasher) -> bool,
        Highlights: FnOnce(&mut PairHasher),
        Tail: FnOnce(&mut PairHasher),
    {
        if !self.can_memo_inline_text() { return None; }
        let srcs = self.sources_slice(src_at, src_n)?;
        if srcs.iter().any(|s| s.open) { return None; }
        let tasks = self.tasks_slice(task_at, task_n)?;
        if self.on_task.is_some() && !self.tasks_read_only && tasks.iter().any(Option::is_some) { return None; }
        let mut h = seed();
        if !content(&mut h) { return None; }
        hash_flow(self.flow.get(), &mut h);
        // Frame and wrap callbacks observe the fence's document-wide ordinal (`src_at`), so a
        // settled block or list item whose earlier siblings gain or lose a fence must not reuse a
        // cached element stamped with the previous ordinal.
        if !srcs.is_empty()
            && (self.code_frame.as_ref().is_some_and(|w| w.frame.is_some() || w.wrap.is_some())
                || self.diagram_frame.is_some())
        {
            src_at.hash(&mut h);
        }
        for s in srcs {
            let lang_gen = super::super::renderers::lang_generation(s.lang.as_deref());
            (&s.lang, s.len, s.coloured, s.open, lang_gen).hash(&mut h);
        }
        // A block with display math or a global runtime code-fence hook builds every time its
        // document does so async/late-installed renderers take effect immediately.
        if srcs.iter().any(|s| {
            super::super::renderers::is_math_fence(s.lang.as_deref())
                || super::super::renderers::has_global_code_hook(s.lang.as_deref())
        }) {
            return None;
        }
        tasks.hash(&mut h);
        highlights(&mut h);
        tail(&mut h);
        Some(h.finish128())
    }

    pub(in crate::markdown) fn settled_code_card_digest(
        &self, code: &str, pre_digest: Option<(u64, u64)>, source: Option<&Source>, map: Option<&SpanMap>,
        wrapped: bool, inline_lang: bool,
    ) -> Option<(u64, u64)> {
        if !self.highlighter.is_builtin() || source.is_some_and(|s| s.open) { return None; }
        // Matches `precompute_block` (`(3u8, code)`) so callers with and without `PreBlock` agree.
        let digest = pre_digest.unwrap_or_else(|| {
            let mut ch = PairHasher::new();
            (3u8, code).hash(&mut ch);
            ch.finish128()
        });
        let mut h = PairHasher::new();
        (3u8, self.base_hash(), wrapped, inline_lang, digest).hash(&mut h);
        match source {
            Some(s) => (1u8, &s.lang, s.len, s.coloured, s.open).hash(&mut h),
            None => 0u8.hash(&mut h),
        }
        if !self.highlights.is_empty() && let Some(m) = map { hash_span_map(m, &mut h); }
        Some(h.finish128())
    }

    pub(in crate::markdown) fn settled_diff_card_digest(
        &self, src: &str, pre_digest: Option<(u64, u64)>, open: bool, map: Option<&SpanMap>,
    ) -> Option<(u64, u64)> {
        if open { return None; }
        // Matches `precompute_block` (`(4u8, false, src)`) for settled diffs.
        let digest = pre_digest.unwrap_or_else(|| {
            let mut dh = PairHasher::new();
            (4u8, false, src).hash(&mut dh);
            dh.finish128()
        });
        let mut h = PairHasher::new();
        (6u8, self.base_hash(), digest).hash(&mut h);
        if !self.highlights.is_empty() && let Some(m) = map { hash_span_map(m, &mut h); }
        Some(h.finish128())
    }

    #[cfg(feature = "math")]
    pub(in crate::markdown) fn settled_math_card_digest(&self, code: &str, ink: Color, avail: Option<f32>, rendered_id: u64) -> (u64, u64) {
        let mut h = PairHasher::new();
        (5u8, self.base_hash(), ink, avail.map(f32::to_bits), rendered_id, code).hash(&mut h);
        h.finish128()
    }

    /// Pre-hashes the table-constant fields shared by every row with the same `(font, color, pad,
    /// cell_role)` so callers clone one [`PairHasher`] prefix per row via
    /// [`Self::finish_table_row_digest`].
    #[allow(clippy::too_many_arguments)]
    pub(in crate::markdown) fn table_row_digest_prefix(
        &self, align: &[Align], table_dir: Option<rune::Direction>, natural: &[f32], min: &[f32],
        widths: Option<&[f32]>, font: TextStyle, color: Color, pad: [f32; 2], cell_role: &'static str,
    ) -> Option<PairHasher> {
        if !self.can_memo_inline_text() { return None; }
        let mut h = self.table_row_hasher();
        (cell_role, font, color, pad.map(f32::to_bits), table_dir).hash(&mut h);
        if self.inline_text.is_some() {
            self.s.text_width.map(f32_bits).hash(&mut h);
        }
        align.len().hash(&mut h);
        for a in align { hash_align(*a, &mut h); }
        natural.len().hash(&mut h);
        for w in natural { w.to_bits().hash(&mut h); }
        min.len().hash(&mut h);
        for w in min { w.to_bits().hash(&mut h); }
        match widths {
            None => 0u8.hash(&mut h),
            Some(ws) => {
                (1u8, ws.len()).hash(&mut h);
                for w in ws { w.to_bits().hash(&mut h); }
            }
        }
        Some(h)
    }

    pub(in crate::markdown) fn finish_table_row_digest(
        &self, prefix: &PairHasher, cells: &[Inline], pre: Option<&PreRow>, maps: &[SpanMap], key: &str, extra: u64,
    ) -> Option<(u64, u64)> {
        let mut h = prefix.clone();
        h.write_u64(extra);
        key.hash(&mut h);
        match pre.filter(|p| self.can_use_pre(p.flags, &p.links)) {
            Some(p) => {
                if !self.can_memo_flags(p.flags) || !self.can_memo_links(!p.links.is_empty()) { return None; }
                p.digest.hash(&mut h);
                self.hash_pre_links(&p.links, &mut h);
            }
            None => {
                cells.len().hash(&mut h);
                for c in cells { if !self.hash_inline_direct(c, &mut h) { return None; } }
            }
        }
        if !self.highlights.is_empty() { hash_span_maps(maps, &mut h); }
        Some(h.finish128())
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::markdown) fn settled_table_row_digest(
        &self, cells: &[Inline], pre: Option<&PreRow>, maps: &[SpanMap], align: &[Align],
        table_dir: Option<rune::Direction>, natural: &[f32], min: &[f32], widths: Option<&[f32]>,
        font: TextStyle, color: Color, pad: [f32; 2], cell_role: &'static str, key: &str, extra: u64,
    ) -> Option<(u64, u64)> {
        let prefix = self.table_row_digest_prefix(align, table_dir, natural, min, widths, font, color, pad, cell_role)?;
        self.finish_table_row_digest(&prefix, cells, pre, maps, key, extra)
    }

    fn hash_link_look_width(&self, url: &str, h: &mut PairHasher) {
        if self.link_keys.link_pill.is_none()
            && let Some((pill, _)) = &self.link_pill
        {
            match pill(url) {
                None => 0u8.hash(h),
                Some((ps, px)) => {
                    (1u8, px.is_some()).hash(h);
                    std::fmt::write(&mut HashFmt(h), format_args!("{ps:?}")).ok();
                    return;
                }
            }
        }
        if let Some(look) = &self.link_look {
            look(url).map(|(sp, _)| (sp.weight.map(f32::to_bits), sp.size.map(f32::to_bits), sp.mono, sp.italic)).hash(h);
        }
    }

    /// Computes an `O(1)` table-level column-width cache key from `pb.digest` when the table is
    /// measured in full and no per-URL or custom-inline callbacks require row-level inspection.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::markdown) fn table_widths_fast_key(
        &self,
        pb: &PreBlock,
        n: usize,
        sampled: bool,
        row_len: usize,
        head_font: TextStyle,
        body_font: TextStyle,
        inline_code_key: (u32, u32, u32, u32, bool, Family, &'static str),
        metrics: crate::MetricsKey,
        cap: f32,
        head_pad: [f32; 2],
    ) -> Option<(u64, u64)> {
        let links = pb.links();
        if !self.can_use_pre(pb.flags, links) {
            return None;
        }
        if !links.is_empty()
            && (self.link_look.is_some()
                || (self.link_pill.is_some() && self.link_keys.link_pill.is_none()))
        {
            return None;
        }
        let mut h = PairHasher::new();
        (1u8, pb.digest, n, sampled, row_len, head_font, body_font).hash(&mut h);
        (
            inline_code_key,
            self.s.linked_code_chip.is_some(),
            metrics,
            self.link_pill.as_ref().map(|(_, tid)| (*tid, self.link_keys.link_pill)),
            cap.to_bits(),
            self.s.table_pad.map(f32::to_bits),
            head_pad.map(f32::to_bits),
            self.s.table_flush_left,
        )
            .hash(&mut h);
        if self.inline_text.is_some() {
            let flow = self.flow.get();
            let tw = self.s.text_width.map(f32_bits);
            (self.base_hash(), tw, self.s.table_head_text, self.s.text, flow.lists, flow.quoted).hash(&mut h);
        }
        Some(h.finish128())
    }

    /// Pre-hashes the table-constant fields shared by [`Self::table_row_width_key`] calls across
    /// one table's rows so each row clones the prefix via [`Self::finish_table_row_width_key`].
    pub(in crate::markdown) fn table_row_width_prefix(
        &self, (n, is_head, cell_color): (usize, bool, Color),
        fkey: TextStyle, inline_code_key: (u32, u32, u32, u32, bool, Family, &'static str), metrics: crate::MetricsKey,
    ) -> PairHasher {
        let mut h = PairHasher::new();
        (
            n,
            fkey,
            inline_code_key,
            self.s.linked_code_chip.is_some(),
            metrics,
            self.link_pill.as_ref().map(|(_, tid)| (*tid, self.link_keys.link_pill)),
        )
            .hash(&mut h);
        if self.inline_text.is_some() {
            let flow = self.flow.get();
            let tw = self.s.text_width.map(f32_bits);
            (self.base_hash(), tw, is_head, cell_color, flow.lists, flow.quoted).hash(&mut h);
        }
        h
    }

    pub(in crate::markdown) fn finish_table_row_width_key(
        &self, prefix: &PairHasher, cells: &[Inline], pre: Option<&PreRow>, n: usize,
    ) -> (u64, u64) {
        let mut h = prefix.clone();
        cells.len().min(n).hash(&mut h);
        match pre.filter(|p| cells.len() <= n && self.can_use_pre(p.flags, &p.links)) {
            Some(p) => {
                p.digest.hash(&mut h);
                for url in &p.links { self.hash_link_look_width(url, &mut h); }
            }
            None => {
                for inl in cells.iter().take(n) {
                    let (resolved, _) = self.resolve_links_with_code(inl);
                    resolved.hash(&mut h);
                    self.hash_emoji(inl, &mut h);
                    for (_, _, url) in &resolved.links { self.hash_link_look_width(url, &mut h); }
                }
            }
        }
        h.finish128()
    }

    pub(in crate::markdown) fn table_row_width_key(
        &self, cells: &[Inline], pre: Option<&PreRow>, meta: (usize, bool, Color),
        fkey: TextStyle, inline_code_key: (u32, u32, u32, u32, bool, Family, &'static str), metrics: crate::MetricsKey,
    ) -> (u64, u64) {
        let prefix = self.table_row_width_prefix(meta, fkey, inline_code_key, metrics);
        self.finish_table_row_width_key(&prefix, cells, pre, meta.0)
    }
}
