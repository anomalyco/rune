//! Rendering helpers for collapsible HTML `<details>` / `<summary>` Markdown blocks.

use std::borrow::Cow;
use std::rc::Rc;

use super::stack::RenderFrame;
use crate::markdown::parser::{DetailsMeta, QuoteMeta};
use crate::markdown::render::inline::ParaJustify;
use crate::markdown::render::{Flow, Renderer};
use crate::markdown::{Block, BlockMap, InlineBlockKind, bidi, memo, plain, unpadded_cow};
use rune::{El, col, row};

/// Builds the body [`RenderFrame::Blocks`] for a `Block::Quote`, skipping `inner[0]` (and starting
/// child keys at `b1`) when the quote is a `<details>` block carrying a parsed `<summary>`.
pub(super) fn quote_body_frame<'a>(
    inner: &'a [Block],
    pre: Option<&'a [Rc<memo::PreBlock>]>,
    inner_maps: &'a [BlockMap],
    meta: &QuoteMeta,
    open_tail: bool,
    allow_memo: bool,
) -> RenderFrame<'a> {
    let skip = usize::from(matches!(meta, QuoteMeta::Details(d) if d.has_summary && !inner.is_empty()));
    let mut frame = RenderFrame::blocks(
        &inner[skip..],
        pre.map(|ps| ps.get(skip..).unwrap_or(&[])),
        inner_maps.get(skip..).unwrap_or(&[]),
        false,
        false,
        open_tail,
        allow_memo,
        col().w_full(),
    );
    if skip > 0
        && let RenderFrame::Blocks { base_idx, .. } = &mut frame
    {
        *base_idx = skip;
    }
    frame
}

pub(super) fn build_details(
    r: &Renderer<'_>,
    meta: &DetailsMeta,
    inner: &[Block],
    inner_maps: &[BlockMap],
    is_open: bool,
    body: Option<El>,
    dir: Option<rune::Direction>,
) -> El {
    let s = r.s;
    let summary_inl = if meta.has_summary
        && let Some(Block::Para(inl)) = inner.first()
    {
        let map = match inner_maps.first() {
            Some(BlockMap::Inline(m)) => Some(m),
            _ => None,
        };
        Some((inl, map))
    } else {
        None
    };
    let label: Cow<'_, str> = match summary_inl {
        Some((inl, _)) => unpadded_cow(&inl.text),
        None => Cow::Borrowed("Details"),
    };
    let mark = if is_open { "▾" } else { "▸" };
    let title = match summary_inl {
        Some((inl, map)) => {
            let flow = r.flow.get();
            let font = if flow.lists > 0 { s.list_body() } else { s.body };
            let color = flow.ink.unwrap_or(s.text);
            r.para(InlineBlockKind::Paragraph, inl, map, font, color, ParaJustify::Ragged)
                .key("b0")
                .shrink()
                .a11y_hidden()
        }
        None => {
            let title_style = rune::TextStyle { weight: s.strong_weight, ..s.body };
            rune::text("Details")
                .key("details-title")
                .font(title_style)
                .color(s.text)
                .wrap()
                .word_break(r.word_break)
                .shrink()
                .a11y_hidden()
        }
    };
    let summary = row()
        .key("details-summary")
        .w_full()
        .gap(6.0)
        .center_y()
        .child(rune::text(mark).key("details-mark").font(s.body).color(s.muted).a11y_hidden())
        .child(title);
    let summary = match r.details.as_ref() {
        Some(w) => (w.toggle)(
            summary
                .role("button")
                .label(label.as_ref())
                .expanded(is_open)
                .focusable(true)
                .press_on_return()
                .cursor(rune::Cursor::Pointer),
            meta.index,
            !is_open,
        ),
        None => summary.role("heading").label(label.as_ref()).focusable(false),
    };
    let mut root = col().role("group").label(label.as_ref()).w_full().gap(4.0).child(summary);
    if let Some(drawn) = body {
        root = root.child(drawn.key("details-body"));
    }
    bidi::directed(root, dir)
}

impl Renderer<'_> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn quote_block(
        &self,
        b: &Block,
        pb: Option<&memo::PreBlock>,
        inner: &[Block],
        map: &BlockMap,
        quote_dir: Option<rune::Direction>,
        open_tail: bool,
        allow_memo: bool,
        dirs: &bidi::Dirs,
        quote_plain_cache: &mut plain::QuotePlainCache,
    ) -> El {
        let (inner_maps, meta) = match map {
            BlockMap::Quote(m, qm) => (m.as_slice(), qm),
            _ => (&[][..], &QuoteMeta::PLAIN),
        };
        if let QuoteMeta::Details(d) = meta && !self.details_is_open(d) {
            self.skip_block_counters(b, pb);
            return build_details(self, d, inner, inner_maps, false, None, quote_dir);
        }
        let q = self.s.quote;
        let saved = self.flow.get();
        let first_task = self.next_task.get();
        if !matches!(meta, QuoteMeta::Details(_)) {
            self.flow.set(Flow { ink: q.text.or(saved.ink), inset: saved.inset + q.width + q.pad, quoted: true, alert: meta.alert(), ..saved });
        }
        self.run_frames(
            vec![
                RenderFrame::quote(b, quote_dir, inner, inner_maps, meta, saved, first_task),
                quote_body_frame(inner, pb.map(memo::PreBlock::inner), inner_maps, meta, open_tail, allow_memo),
            ],
            dirs,
            quote_plain_cache,
            None,
        )
    }
}
