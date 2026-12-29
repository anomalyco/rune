//! Markdown (rune-markdown): headings, paragraphs, emphasis, inline code, code blocks, lists
//! (with GFM task checkboxes; see [`Markdown::on_task`]), block quotes, rules, links, GFM tables,
//! ```` ```diff ```` fences and (with the `mermaid` feature) ```` ```mermaid ```` diagrams,
//! rendered from a [`MarkdownStyle`]. Fences are syntax-coloured by [`crate::syntax`] when
//! the default `syntax` feature is enabled (plain monospace otherwise), or by an app's own
//! highlighter ([`Markdown::highlight`]). Partial input
//! while streaming is fine: an unclosed fence is a code block that keeps growing (a diagram
//! fence draws as it grows; see Diagrams).
//!
//! ```
//! # use rune_kit_core::{Kit, Markdown, MarkdownStyle};
//! # struct App;
//! # impl App { fn open(&mut self, _: &str) {} }
//! # struct Msg { text: String }
//! # let message = Msg { text: "# Hello".into() };
//! # let dark = true;
//! # let kit = Kit::neutral(dark);
//! let view = Markdown::new(&message.text).reveal(0.18).on_link(|s: &mut App, url| s.open(url)).build(&kit);
//! // Without a Kit:
//! let view = Markdown::new(&message.text).render(&MarkdownStyle::neutral(dark));
//! ```
//!
//! **Cost.** [`parse_cached`] keeps the parse of every source string the last two commits drew
//! (and others up to a memory budget), so re-rendering unchanged text (every frame of an
//! animation, a transcript of any length) parses nothing. A growing stream parses only from the
//! start of its last top-level block each time it grows.
//!
//! **Nesting & stack.** Container nesting (`<blockquote>`, `<ul>`/`<ol>`, `<li>`) is bounded at
//! `511` open elements (`255` nested lists, `1` quote + `255` nested lists, or `510` nested block
//! quotes on Windows, macOS, and Linux; on targets without `rune-taffy` stack continuation such as
//! `wasm32`, `ios`, and `android`, flex-container nesting caps at `770` so pure `<blockquote>`
//! nesting stops at `385` while all `255` list levels still nest). Past the bound, deeper list
//! items flatten as siblings in the innermost list and deeper quotes merge into the innermost
//! quote (with no visual marker at the flattening bound); past `64` flattened items or blocks in a
//! single container, the remaining lines are kept intact in one selectable, searchable plain block
//! preceded by a visible [`rune::Label::MoreNestedLines`] marker so no text is ever dropped.
//! `Markdown`'s own parser, direction pre-pass, plain text formatter and element builder run
//! iteratively (`O(1)` call stack), while Rune's commit flatten and layout recurse up to `~1,020`
//! elements on desktop (`~2.7 MiB` without `rune-taffy` stack continuation, `< 1 MiB` with it) and
//! `~770` elements on unguarded targets (`~1.05 MiB` of WebAssembly shadow stack). Web builds
//! should link with at least `-C link-arg=-zstack-size=2097152` (`2 MiB`), and native targets
//! without `stacker` should reserve at least `4 MiB` of UI-thread stack.
//!
//! **Keys.** Top-level blocks are keyed `b{index}` (or by [`Markdown::block_keys`]), list items
//! `i{index}` and their blocks by `b{index}` inside the item. Appending to a stream only ever
//! changes the last block or adds blocks after it, so earlier blocks keep their keys and never
//! remount. Give the `Markdown` root its own key when more than one is on screen.
//!
//! See [`Table`] for sizing and streaming and [`TablePlan`] for virtual rows.
//!
//! **Diagrams** (`mermaid` feature) draw from their complete lines while the fence is still
//! open, and the source shows as a code block only for what the subset doesn't cover. With
//! [`Markdown::streaming`] on, nothing shows until the first lines read (never a flash of the
//! source), then each new node fades and grows in, each edge draws on from its source to its
//! target, and what's there glides to its new place; the closing fence changes nothing. Off, a
//! diagram shows whole the frame it mounts.

use std::cell::{Cell, RefCell};
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::rc::Rc;

use rune_markdown::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use rune::{
    Align, Color, Cursor, El, Family, Link, LinkPaint, Span, TextHighlight, TextStyle, Tx, col, el, icon, rich, row,
    text,
};

use crate::Kit;

mod autolink;
mod bidi;
mod builder;
mod cache;
mod dialect;
mod emoji;
mod find;
mod frames;
mod highlight;
mod image;
mod inline_text;
mod interrupt;
mod link_icon;
mod links;
mod margin;
mod memo;
mod parser;
mod plain;
mod render;
mod renderers;
mod shortcuts;
mod source_map;
mod stream;
mod style;
mod table;
mod task;
mod text_links;
mod transform;

pub use bidi::{block_dir, inline_dir, prose_dir, table_dir};
pub use dialect::Dialect;
pub use source_map::MarkdownSourceMap;
pub use find::{Case, Rendered, TextStep, find, find_with, find_with_transform};
pub use frames::{AlertKind, CodeFrame, DiagramFrame, DiffFrame, QuoteFrame, TableFrame, TableHeaderCell};
pub use image::{ImageFrame, MissingImage};
pub use inline_text::{InlineBlockKind, InlineBoxItem, InlineBoxPlacement, InlineDecorations, InlineTextCtx};
pub use renderers::{
    FenceContext, FenceRenderer, FenceRendererFn, InlineMathContext, InlineMathRenderer, InlineMathRendererFn,
    MarkdownRenderers, RendererClient, SharedFenceRenderer, SharedInlineMathRenderer, has_diagram_renderer,
    has_fence_renderer, has_inline_math_renderer, has_math_renderer, install_diagram_renderer, install_fence,
    install_fence_placeholder, install_inline_math_renderer, install_math_renderer, renderer_generation,
    uninstall_diagram_renderer, uninstall_fence, uninstall_fence_placeholder, uninstall_inline_math_renderer,
    uninstall_math_renderer,
};
pub use style::{DEFAULT_DIAGRAM_MAX_ITEMS, DiagramPaint, ListMarker, MAX_DIAGRAM_ITEMS, MarkdownStyle};
pub use table::{Table, TableBleed, TablePlan, TableShrink};
pub use task::TaskActiveMark;
pub use text_links::TextLink;
pub use transform::{InputEdit, InputTransform, parse_with_transform};

use crate::budget::Budget;
pub use crate::syntax::Syntax;
use crate::syntax::{Highlighter, SyntaxTheme};
pub use cache::{
    AppendableSource, MarkdownSource, StreamSourceKey, parse_cached, parse_cached_with, parse_cached_with_transform,
    trim_unused,
};
pub use highlight::{Highlight, HighlightItem};
use builder::VisibleBlocksWire;
use links::{CodeLink, LinkHelp, LinkLook, LinkRing, LinkTargets, LinkWire};
#[cfg(test)]
use memo::{block_builds, reset_block_builds};
pub use parser::{parse, parse_with};

use autolink::autolink_inline;
#[cfg(test)]
use cache::{
    CACHE, PARSES, REPARSED_BLOCKS, STREAMS, doc_cached, doc_cached_with_meta, stream_cached, stream_cached_with_meta,
};
use cache::{
    CopySourceOwner, compute_src_digest, copy_src_string, doc_cached_for_render, doc_cached_verified,
    insert_src_hints, lookup_src_hints, stream_cached_verified, stream_cached_with_transform,
};
pub(super) use frames::CodeWire;
use frames::FrameWire;
use frames::{AlertTitleWire, CodeFrameFn, CodeWrapFn, DetailsWire, DiffFrameFn, QuoteWire, TableCollapsedFn, TableColumnHiddenFn, TableFrameFn, TableHeaderCellFn, TaskWire};
#[cfg(test)]
use parser::parse_doc;
#[cfg(test)]
use parser::unpadded;
use parser::{BlockMap, CLOSE, Cut, LINK_CLOSE, PAD, ParsedDoc, Source, SpanMap, parse_doc_with, unpadded_cow};
#[cfg(test)]
use render::test_renderer;
use render::{Renderer, hash_of, rendered_keys, source_copy};
#[cfg(test)]
use stream::parse_streaming_with;
use task::{TaskPaint, TaskState, active_box, active_mark};

/// An inline style run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Style {
    Code,
    /// The narrow no-break spaces around inline code (CSS's `padding: 0 4px`).
    CodePad,
    Strong,
    Em,
    Strike,
    Link,
    /// Inline math (`$…$`, `\(…\)`, `$$…$$`, `math` feature), its source as written: it draws
    /// rendered once ready, and as that source until then or when it fails.
    Math,
}

/// Text with styled and linked byte ranges.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Inline {
    pub text: String,
    /// Packed `u32` byte ranges into `text` (`12 B/entry` vs `24 B/entry` on 64-bit targets).
    pub spans: Vec<(u32, u32, Style)>,
    /// Byte ranges into `text` and the destination of each link.
    pub links: Vec<(usize, usize, String)>,
}

const _: () = assert!(std::mem::size_of::<(u32, u32, Style)>() == 12);

/// Pushes a styled byte range onto `spans`, returning `false` without pushing if either offset
/// exceeds `u32::MAX`.
#[inline]
pub(super) fn push_span(spans: &mut Vec<(u32, u32, Style)>, start: usize, end: usize, style: Style) -> bool {
    let (Ok(a), Ok(b)) = (u32::try_from(start), u32::try_from(end)) else {
        return false;
    };
    spans.push((a, b, style));
    true
}

/// A block of the parsed document.
#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Para(Inline),
    Heading(u8, Inline),
    Code(String),
    List {
        start: Option<u64>,
        items: Vec<Vec<Block>>,
    },
    Quote(Vec<Block>),
    Rule,
    /// A GFM table.
    Table(Table),
    /// A ```` ```diff ```` (or `patch`) fence.
    Diff(String),
    /// A ```` ```mermaid ```` fence, closed or still arriving.
    Mermaid(String),
    /// An image (`![alt](src "title")`) that stands as a block of its own, as `markdown.css`'s
    /// `img { display: block }` sets one: a paragraph around it splits into the text before
    /// and after it. An image inside a link or emphasis stays its alt text in the line.
    Image {
        src: String,
        alt: String,
        title: String,
    },
}

/// Markdown source as an element. See the module docs for cost and keys.
pub struct Markdown {
    src: MarkdownSource,
    key: Option<String>,
    stream_key: Option<StreamSourceKey>,
    style: Option<MarkdownStyle>,
    block_keys: Vec<(usize, String)>,
    highlights: highlight::Highlights,
    dialect: Dialect,
    input_transform: Option<InputTransform>,
    reveal: f32,
    reveal_unit: rune::RevealUnit,
    reveal_caret: Option<rune::Live<[f32; 4]>>,
    streaming: bool,
    streaming_motion: bool,
    stable_block_paths: bool,
    windowed: bool,
    on_visible_blocks: Option<VisibleBlocksWire>,
    on_visible_blocks_key: Option<u64>,
    on_link: Option<LinkWire>,
    on_link_call: Option<links::ErasedLinkCall>,
    on_highlight: Option<links::HighlightWire>,
    on_link_secondary: Option<LinkWire>,
    on_link_hover: Option<LinkWire>,
    link_keys: links::LinkMemoKeys,
    link_menu: bool,
    link_look: Option<LinkLook>,
    link_help: Option<LinkHelp>,
    on_task: Option<TaskWire>,
    tasks_read_only: bool,
    link_ring: Option<LinkRing>,
    link_targets: Option<LinkTargets>,
    code_link: Option<CodeLink>,
    text_links: Option<text_links::TextLinksWire>,
    inline_text: Option<inline_text::InlineTextWire>,
    inline_text_key: Option<u64>,
    selectable: bool,
    drag_selection: bool,
    word_at: Option<LinkWire>,
    copy_source: bool,
    copy_source_with: Option<source_map::CopySourceWithFn>,
    copy_html: bool,
    mono_tab_columns: std::num::NonZeroU8,
    scroll_wide: bool,
    wrap_code: bool,
    wrap_anywhere: bool,
    word_break: rune::WordBreak,
    tentative: Option<rune::Direction>,
    highlighter: Highlighter,
    renderers: Option<MarkdownRenderers>,
    diagram_frame: Option<FrameWire>,
    diagram_frame_key: Option<u64>,
    code_frame: Option<CodeFrameFn>,
    code_frame_key: Option<u64>,
    diff_frame: Option<DiffFrameFn>,
    code_wrap: Option<CodeWrapFn>,
    code_wrap_key: Option<u64>,
    quote_frame: Option<QuoteWire>,
    alert_title: Option<AlertTitleWire>,
    alert_title_key: Option<u64>,
    details: Option<DetailsWire>,
    table_frame: Option<TableFrameFn>,
    table_header_cell: Option<TableHeaderCellFn>,
    table_frame_key: Option<u64>,
    table_collapsed: Option<TableCollapsedFn>,
    table_column_hidden: Option<TableColumnHiddenFn>,
    table_state_key: Option<u64>,
    link_favicon: Option<link_icon::FaviconWire>,
    link_mark: Option<link_icon::LinkMarkWire>,
    link_pill: Option<links::LinkPillWire>,
    emoji: Option<emoji::EmojiWire>,
    images: Option<image::ImageWire>,
    on_image: Option<image::ImagePress>,
    missing_image: MissingImage,
    trailing_last_line: Option<(f32, El)>,
    justify: bool,
    reveal_lines: Option<f32>,
    heading_level_offset: u8,
    preserve_list_numbers: bool,
}

#[cfg(test)]
thread_local! {
    static RENDERS: Cell<usize> = const { Cell::new(0) };
}

impl Markdown {
    pub fn build(mut self, k: &Kit) -> El {
        let style = self.style.take().unwrap_or_else(|| MarkdownStyle::from_kit(k));
        self.render(&style)
    }

    /// Builds with `style`, for apps without a [`Kit`] (see [`MarkdownStyle::neutral`]).
    pub fn render(self, style: &MarkdownStyle) -> El {
        self.render_inner(style, None)
    }

    pub(super) fn render_inner(mut self, style: &MarkdownStyle, borrowed_src: Option<&str>) -> El {
        let reveal_caret = self.reveal_caret.take();
        let root_key = self.key.take();
        let src_ref = borrowed_src.unwrap_or_else(|| self.src.as_str());
        let doc_id = render::greedy_doc_id(
            root_key.as_deref(),
            self.stream_key,
            &self.block_keys,
            self.dialect,
            self.input_transform.as_ref(),
        );
        let view_doc_slot = if doc_id.is_none() { render::next_view_doc_slot() } else { None };
        let base_can_cache = !self.streaming
            && self.stream_key.is_none()
            && self.on_visible_blocks.as_ref().is_none_or(|w| !w.captures || self.on_visible_blocks_key.is_some())
            && links::wire_memoable(self.on_link.as_ref(), self.link_keys.on_link)
            && links::wire_memoable(self.on_link_secondary.as_ref(), self.link_keys.on_link_secondary)
            && links::wire_memoable(self.on_link_hover.as_ref(), self.link_keys.on_link_hover)
            && links::highlight_wire_memoable(self.on_highlight.as_ref(), self.link_keys.on_highlight)
            && links::wire_memoable(self.word_at.as_ref(), None)
            && self.link_look.is_none()
            && (self.link_help.is_none() || self.link_keys.link_help.is_some())
            && self.link_ring.is_none()
            && self.link_targets.is_none()
            && self.code_link.is_none()
            && self.input_transform.is_none()
            && self.text_links.is_none()
            && self.inline_text.is_none()
            && self.on_task.is_none()
            && !(self.selectable && (self.copy_source || self.copy_source_with.is_some() || !self.copy_html))
            && self.mono_tab_columns == rune::text::DEFAULT_MONO_TAB_COLUMNS
            && self.highlighter.is_builtin()
            && self.renderers.is_none()
            && (self.diagram_frame.is_none() || self.diagram_frame_key.is_some())
            && (self.code_frame.is_none() || self.code_frame_key.is_some())
            && self.diff_frame.is_none()
            && (self.code_wrap.is_none() || self.code_wrap_key.is_some())
            && self.quote_frame.is_none()
            && (self.alert_title.is_none() || self.alert_title_key.is_some())
            && self.details.is_none()
            && ((self.table_frame.is_none() && self.table_header_cell.is_none()) || self.table_frame_key.is_some())
            && ((self.table_collapsed.is_none() && self.table_column_hidden.is_none()) || self.table_state_key.is_some())
            && (self.link_favicon.is_none() || self.link_keys.link_favicon.is_some())
            && (self.link_mark.is_none() || self.link_keys.link_mark.is_some())
            && self.link_pill.is_none()
            && self.emoji.is_none()
            && self.images.is_none()
            && self.on_image.is_none()
            && self.trailing_last_line.is_none();
        let cache_meta = if base_can_cache {
            let (fx, hit) = lookup_src_hints(src_ref);
            let (hints, digest) = match hit {
                Some((hints, digest)) => (hints, Some(digest)),
                None => (renderers::scan_cache_source_hints(src_ref), None),
            };
            let can_memo = !(cfg!(feature = "mermaid") && hints.has_mermaid())
                && !(cfg!(feature = "math") && hints.may_have_math())
                && !((hints.has_fence() || hints.may_have_math()) && renderers::has_any_global_renderer());
            can_memo.then(|| {
                let digest = digest.unwrap_or_else(|| {
                    let d = compute_src_digest(src_ref);
                    if let Some(fx) = fx {
                        insert_src_hints(src_ref, fx, hints, d);
                    }
                    d
                });
                (hints, digest)
            })
        } else {
            None
        };
        let settled_greedy_tail =
            !self.streaming && self.justify && self.reveal_lines.is_none() && render::has_streamed_greedy_doc(doc_id);
        let mut fence_doc = doc_id;
        let table_stamp = if !self.streaming && self.scroll_wide && cache_meta.as_ref().is_none_or(|(h, _)| h.has_pipe()) {
            table::maybe_advance_settled_doc(style, &mut fence_doc, view_doc_slot)
        } else {
            0
        };
        let root = if let Some((hints, src_digest)) = cache_meta {
            let renderer_gen =
                if hints.has_fence() || hints.may_have_math() { renderers::renderer_generation() } else { 0 };
            // `base_can_cache` already excludes `renderers`, active global fence/math hooks, and
            // built-in math (including entity/backslash-escaped fence labels), so only windowed
            // height estimates, GFM tables, and keyed `code_frame` (`CodeFrame::overflows`) read
            // `text_width` (`diagram_frame`, `code_wrap`, `link_help`, and `link_favicon` do not).
            let include_text_width =
                self.windowed || self.on_visible_blocks.is_some() || hints.has_pipe() || self.code_frame.is_some();
            let mut h = self.memo_digest(
                src_ref.len(),
                src_digest,
                style,
                include_text_width,
                root_key.as_deref(),
                doc_id,
                settled_greedy_tail,
                renderer_gen,
            );
            if table_stamp != 0 {
                let mut mh = memo::PairHasher::new();
                (h, table_stamp).hash(&mut mh);
                h = mh.finish128();
            }
            rune::memo::cached(h, || {
                let fence_doc = fence_doc.or_else(|| view_doc_slot.map(render::finish_view_doc_id));
                self.render_uncached(style, borrowed_src, doc_id, fence_doc, settled_greedy_tail, true)
            })
        } else {
            let fence_doc = fence_doc.or_else(|| view_doc_slot.map(render::finish_view_doc_id));
            self.render_uncached(style, borrowed_src, doc_id, fence_doc, settled_greedy_tail, false)
        };
        let root = if let Some(k) = root_key { root.key(k) } else { root };
        if let Some(live) = reveal_caret { root.reveal_caret_into(&live) } else { root }
    }

    #[allow(clippy::too_many_arguments)]
    fn memo_digest(
        &self,
        src_len: usize,
        src_digest: (u64, u64),
        style: &MarkdownStyle,
        include_text_width: bool,
        root_key: Option<&str>,
        doc_id: Option<u64>,
        settled_greedy_tail: bool,
        renderer_gen: u64,
    ) -> (u64, u64) {
        let style_digest = style::hash::cached_digest(style);
        let opt_doc_id = if settled_greedy_tail || self.windowed || self.on_visible_blocks.is_some() {
            doc_id
        } else {
            None
        };
        let opt_reveal_lines = self.reveal_lines.map(f32::to_bits);
        let has_extras = include_text_width
            || root_key.is_some()
            || !self.block_keys.is_empty()
            || !self.highlights.is_empty()
            || opt_doc_id.is_some()
            || opt_reveal_lines.is_some()
            || self.code_frame.is_some()
            || self.diagram_frame.is_some()
            || self.code_wrap.is_some()
            || self.alert_title.is_some()
            || self.table_frame.is_some()
            || self.table_header_cell.is_some()
            || self.table_collapsed.is_some()
            || self.table_column_hidden.is_some()
            || self.on_visible_blocks.is_some()
            || self.on_link.is_some()
            || self.on_link_secondary.is_some()
            || self.on_link_hover.is_some()
            || self.on_highlight.is_some()
            || self.link_help.is_some()
            || self.link_favicon.is_some()
            || self.link_mark.is_some()
            || self.word_at.is_some();
        let Dialect { autolink, autolink_code, hard_breaks, html_as_text, html_breaks, math_allow_suffix, alerts, details, footnotes } = self.dialect;
        let reveal_unit = match self.reveal_unit {
            rune::RevealUnit::Word => 0u32,
            rune::RevealUnit::Grapheme => 1u32,
        };
        let missing_image = match self.missing_image {
            MissingImage::Glyph => 0u32,
            MissingImage::AltText => 1u32,
            MissingImage::Hidden => 2u32,
        };
        let tentative = match self.tentative {
            None => 0u32,
            Some(rune::Direction::Ltr) => 1u32,
            Some(rune::Direction::Rtl) => 2u32,
            Some(rune::Direction::Auto) => 3u32,
        };
        let flags = u32::from(self.streaming_motion)
            | (u32::from(self.stable_block_paths) << 1)
            | (u32::from(self.tasks_read_only) << 2)
            | (u32::from(self.link_menu) << 3)
            | (u32::from(self.selectable) << 4)
            | (u32::from(self.scroll_wide) << 5)
            | (u32::from(self.wrap_code) << 6)
            | (u32::from(self.wrap_anywhere) << 7)
            | (u32::from(self.justify) << 8)
            | (u32::from(settled_greedy_tail) << 9)
            | (u32::from(self.windowed) << 10)
            | (u32::from(autolink) << 11)
            | (u32::from(autolink_code) << 12)
            | (u32::from(hard_breaks) << 13)
            | (u32::from(html_as_text) << 14)
            | (u32::from(math_allow_suffix) << 15)
            | (reveal_unit << 16)
            | (missing_image << 17)
            | (tentative << 19)
            | (u32::from(has_extras) << 21)
            | (u32::from(include_text_width) << 22)
            | (u32::from(self.preserve_list_numbers) << 23)
            | (u32::from(self.heading_level_offset) << 24);
        let words: [u64; 8] = [
            src_len as u64,
            src_digest.0,
            src_digest.1,
            style_digest.0,
            style_digest.1,
            renderer_gen,
            (u64::from(self.reveal.to_bits()) << 32) | u64::from(flags),
            u64::from(alerts) | (u64::from(details) << 1) | (u64::from(html_breaks) << 2) | (u64::from(footnotes) << 3) | (u64::from(self.drag_selection) << 4) | (u64::from(self.word_break as u8) << 8),
        ];
        let mut buf = [0u8; 64];
        for (chunk, word) in buf.chunks_exact_mut(8).zip(words) {
            chunk.copy_from_slice(&word.to_ne_bytes());
        }
        let mut h = memo::PairHasher::new();
        h.write(&buf);
        if has_extras {
            include_text_width.then(|| style.text_width.map(style::hash::f32_bits)).hash(&mut h);
            root_key.hash(&mut h);
            self.block_keys.hash(&mut h);
            self.highlights.hash(&mut h);
            opt_doc_id.hash(&mut h);
            opt_reveal_lines.hash(&mut h);
            let has_table_frame = self.table_frame.is_some() || self.table_header_cell.is_some();
            let has_table_state = self.table_collapsed.is_some() || self.table_column_hidden.is_some();
            let frame_keys = (
                self.code_frame.as_ref().and(self.code_frame_key),
                self.diagram_frame.as_ref().and(self.diagram_frame_key),
                self.code_wrap.as_ref().and(self.code_wrap_key),
                self.alert_title.as_ref().map(|w| (w.type_id, self.alert_title_key)),
                has_table_frame.then_some(self.table_frame_key).flatten(),
                has_table_state.then_some(self.table_state_key).flatten(),
            );
            let link_ident = (
                self.on_link.as_ref().map(|w| (w.type_id, self.link_keys.on_link)),
                self.on_link_secondary.as_ref().map(|w| (w.type_id, self.link_keys.on_link_secondary)),
                self.on_link_hover.as_ref().map(|w| (w.type_id, self.link_keys.on_link_hover)),
                self.on_highlight.as_ref().map(|w| (w.type_id, self.link_keys.on_highlight)),
                self.link_help.as_ref().map(|(_, tid)| (*tid, self.link_keys.link_help)),
                self.link_favicon.as_ref().map(|(_, tid)| (*tid, self.link_keys.link_favicon)),
                self.link_mark.as_ref().map(|(_, tid)| (*tid, self.link_keys.link_mark)),
            );
            frame_keys.hash(&mut h);
            link_ident.hash(&mut h);
            self.word_at.as_ref().map(|w| w.type_id).hash(&mut h);
            self.on_visible_blocks.as_ref().map(|w| (w.type_id, self.on_visible_blocks_key)).hash(&mut h);
        }
        h.finish128()
    }

    fn render_uncached(
        mut self,
        style: &MarkdownStyle,
        borrowed_src: Option<&str>,
        doc_id: Option<u64>,
        fence_doc: Option<u64>,
        settled_greedy_tail: bool,
        root_cached: bool,
    ) -> El {
        #[cfg(test)]
        RENDERS.with(|n| n.set(n.get() + 1));
        let src_ref = borrowed_src.unwrap_or_else(|| self.src.as_str());
        let stable_paths = self.stable_block_paths && !self.windowed;
        // Under an outer digest memo, nested `memo::cached` keys are bound to the outer digest, so
        // they cannot hit when the root misses and never run when the root hits. Keep them on for
        // windowed views (row closures run lazily outside the root scope) and stable chunk paths.
        let allow_inner_memo = !(root_cached && !self.windowed && !stable_paths);
        let need_meta = allow_inner_memo
            || self.text_links.is_some()
            || self.windowed
            || self.streaming
            || self.stream_key.is_some();
        let ((blocks, sources, tasks, starts, maps), meta, chunks, copy_snap, keys) = self.prepare_document(
            src_ref,
            self.selectable && self.copy_source && borrowed_src.is_some(),
            need_meta,
        );
        let has_meta = meta.len() == blocks.len();
        let dirs = if has_meta { bidi::Dirs::default() } else { bidi::Dirs::new(&blocks) };
        let root_dir = if has_meta {
            chunks.as_deref().map_or_else(|| meta.iter().find_map(|p| p.dir), |c| c.root_dir(&meta))
        } else {
            blocks.iter().find_map(|b| dirs.of(b))
        }
        .or(self.tentative);
        if blocks.is_empty() && (self.streaming || settled_greedy_tail) {
            render::clear_streamed_greedy_doc(doc_id);
        }
        let tail_para_closed = self.streaming
            && self.justify
            && self.reveal_lines.is_none()
            && self.input_transform.is_none()
            && render::doc_tail_para_closed(src_ref, &blocks, &maps);
        let verified_stream = self
            .stream_key
            .filter(|sk| sk.len == src_ref.len() && self.input_transform.is_none())
            .map(|sk| render::VerifiedStream {
                source_id: sk.source_id,
                epoch: sk.epoch,
                dialect: self.dialect,
                streaming: self.streaming,
            });
        let list_numbers = if self.preserve_list_numbers && !tasks.is_empty() && parser::has_ordered_list(&blocks) {
            let nums = parser::written_list_numbers(src_ref, self.dialect);
            (nums.len() == tasks.len()).then(|| Rc::new(nums))
        } else {
            None
        };
        let copy_src = if self.selectable && self.copy_source {
            let owned_src = std::mem::take(&mut self.src);
            Some(Rc::new(match (borrowed_src, copy_snap) {
                (_, Some(owner)) => owner,
                (None, None) => CopySourceOwner::Source(owned_src),
                (Some(s), None) => CopySourceOwner::Owned(copy_src_string(s)),
            }))
        } else {
            None
        };
        let trailing_last_line = RefCell::new(self.trailing_last_line.take());
        let r = Renderer {
            trailing_last_line,
            doc_id,
            fence_doc,
            verified_stream,
            settled_greedy_tail,
            allow_inner_memo,
            tail_para_closed,
            list_numbers,
            ..self.renderer(style, sources, tasks)
        };
        let windowed_blocks = self.windowed && blocks.len() > render::WINDOW_BLOCKS_MIN;
        let virtual_blocks = windowed_blocks || self.on_visible_blocks.is_some();
        let stable = stable_paths && !virtual_blocks && !blocks.is_empty();
        let chunked = !virtual_blocks && keys.is_empty()
            && (stable || (blocks.len() > render::LEAF_SIZE && chunks.is_some()));
        // The settled parser needs no incremental summaries. An empty index renders the
        // same ranges without claiming any cached groups.
        let empty;
        let render_chunks = if chunked && (chunks.is_none() || r.list_numbers.is_some()) {
            empty = render::ChunkIndex::default();
            Some(&empty)
        } else if chunked || virtual_blocks {
            chunks.as_deref()
        } else {
            None
        };
        // The document reads the way its first words do; until any arrive, the way it was asked.
        let root = memo::with_renderer(&r, || {
            bidi::directed(
                r.blocks_with_chunks(
                    &blocks,
                    has_meta.then_some(meta.as_slice()),
                    render_chunks,
                    &maps,
                    &starts,
                    &keys,
                    true,
                    &dirs,
                    copy_src.clone(),
                ),
                root_dir,
            )
            .selection_group(self.selectable)
        });
        let root = if self.streaming && !self.streaming_motion { root.instant_changes() } else { root };
        let copy_html = self.copy_html;
        let plain_fallback = move |sel: &rune::TextSelection| {
            (!copy_html && (!sel.text().is_empty() || sel.truncated())).then(|| sel.text().to_owned())
        };
        let copy_with = if self.selectable { self.copy_source_with.clone() } else { None };
        let root = if copy_src.is_some() || copy_with.is_some() {
            let names = if chunked || (virtual_blocks && keys.is_empty()) {
                Vec::new()
            } else {
                rendered_keys(blocks.len(), &keys)
            };
            let smap = copy_with.as_ref().map(|_| {
                let map_rc = if virtual_blocks {
                    Rc::new(maps.as_slice().to_vec())
                } else {
                    Rc::clone(&maps)
                };
                MarkdownSourceMap::from_parts(map_rc, names.clone(), chunked, virtual_blocks)
            });
            if virtual_blocks {
                // Detach from `Parsed`'s `Rc<Vec<usize>>` so streaming appends keep strong count 1.
                let starts_copy: Box<[usize]> = starts.as_slice().into();
                root.selection_copy(move |sel| {
                    copy_with
                        .as_ref()
                        .zip(smap.as_ref())
                        .and_then(|(f, m)| f(sel, m))
                        .or_else(|| {
                            copy_src
                                .as_ref()
                                .and_then(|cs| cs.with_str(|s| source_copy(s, &starts_copy, &names, false, true, sel)))
                        })
                        .or_else(|| plain_fallback(sel))
                })
            } else {
                root.selection_copy(move |sel| {
                    copy_with
                        .as_ref()
                        .zip(smap.as_ref())
                        .and_then(|(f, m)| f(sel, m))
                        .or_else(|| {
                            copy_src
                                .as_ref()
                                .and_then(|cs| cs.with_str(|s| source_copy(s, &starts, &names, chunked, false, sel)))
                        })
                        .or_else(|| plain_fallback(sel))
                })
            }
        } else if self.selectable && !copy_html {
            root.selection_copy(plain_fallback)
        } else {
            root
        };
        if self.selectable && !self.copy_html {
            root.selection_copy_html(|_| None)
        } else {
            root
        }
    }
}

#[cfg(test)]
mod block_window_tests;
#[cfg(test)]
mod details_tests;
#[cfg(test)]
mod growth_window_tests;
#[cfg(test)]
mod hard_breaks_tests;
#[cfg(test)]
mod html_as_text_tests;
#[cfg(test)]
mod inline_code_features_tests;
#[cfg(test)]
mod justify_stream_tests;
#[cfg(test)]
mod justify_tests;
#[cfg(test)]
mod mermaid_stream_tests;
#[cfg(test)]
mod perf_tests;
#[cfg(test)]
mod renderers_tests;
#[cfg(test)]
mod resize_memo_tests;
#[cfg(test)]
mod streaming_chunk_tests;
#[cfg(test)]
mod streaming_motion_tests;
#[cfg(test)]
mod streaming_reveal_window_tests;
#[cfg(test)]
mod streaming_table_perf_tests;
#[cfg(test)]
mod style_tests;
#[cfg(test)]
mod table_tests;
#[cfg(test)]
mod task_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod trailing_tests;
#[cfg(test)]
mod visible_blocks_tests;
#[cfg(test)]
mod wrap_diff_tests;
