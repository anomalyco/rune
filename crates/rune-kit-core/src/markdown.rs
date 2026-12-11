//! Markdown (pulldown-cmark): headings, paragraphs, emphasis, inline code, code blocks, lists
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
//! **Tables** size each column to its content. A table that doesn't fit shrinks its columns in
//! proportion to their content (wrapping cell text), down to each column's longest word capped at
//! [`MarkdownStyle::table_min_column`]; past that it clips. While a stream is inside a table (the
//! last row has no newline yet and [`Markdown::streaming`] is on), the row still arriving doesn't
//! widen columns, so columns move at most once per finished row. Otherwise the text is taken as
//! whole, and a table ending it sizes to every row. A trailing `| a | b |` line is already drawn
//! as the header it is about to become; while streaming, a trailing `| a` line that can't be one
//! yet draws nothing until it is a table or the next line shows it isn't.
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

use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use rune::{Align, Color, Cursor, El, Family, Link, LinkPaint, Span, TextHighlight, TextStyle, Tx, col, el, icon, rich, row, text};

use crate::Kit;

mod autolink;
mod bidi;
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
mod stream;
mod style;
mod table;
mod task;
mod text_links;
mod transform;

pub use dialect::Dialect;
pub use find::{Case, Rendered, find, find_with, find_with_transform};
pub use frames::{CodeFrame, DiagramFrame, DiffFrame, QuoteFrame};
pub use image::{ImageFrame, MissingImage};
pub use inline_text::{InlineBlockKind, InlineBoxItem, InlineBoxPlacement, InlineDecorations, InlineTextCtx};
pub use renderers::{
    FenceContext, FenceRenderer, FenceRendererFn, InlineMathContext, InlineMathRenderer,
    InlineMathRendererFn, MarkdownRenderers, RendererClient, SharedFenceRenderer,
    SharedInlineMathRenderer, has_diagram_renderer, has_fence_renderer, has_inline_math_renderer,
    has_math_renderer, install_diagram_renderer, install_fence, install_fence_placeholder,
    install_inline_math_renderer, install_math_renderer, renderer_generation,
    uninstall_diagram_renderer, uninstall_fence, uninstall_fence_placeholder,
    uninstall_inline_math_renderer, uninstall_math_renderer,
};
pub use style::{DiagramPaint, MarkdownStyle};
pub use table::TableShrink;
pub use task::TaskActiveMark;
pub use text_links::TextLink;
pub use transform::{InputEdit, InputTransform, parse_with_transform};

use crate::budget::Budget;
use crate::syntax::{Highlighter, SyntaxTheme};
pub use crate::syntax::Syntax;
use links::{CodeLink, LinkHelp, LinkLook, LinkRing, LinkTargets, LinkWire};
pub use cache::{
    AppendableSource, MarkdownSource, StreamSourceKey, parse_cached, parse_cached_with,
    parse_cached_with_transform, trim_unused,
};
#[cfg(test)]
use memo::{block_builds, reset_block_builds};
pub use highlight::{Highlight, HighlightItem};
pub use parser::{parse, parse_with};

use autolink::autolink_inline;
#[cfg(test)]
use cache::{CACHE, PARSES, REPARSED_BLOCKS, STREAMS, doc_cached, doc_cached_with_meta, stream_cached, stream_cached_with_meta};
use cache::{
    CopySourceOwner, copy_src_string, doc_cached_verified, doc_cached_with_transform,
    stream_cached_verified, stream_cached_with_transform,
};
pub(super) use frames::CodeWire;
use frames::FrameWire;
use frames::{CodeFrameFn, CodeWrapFn, DiffFrameFn, QuoteWire, TaskWire};
use task::{TaskPaint, TaskState, active_box, active_mark};
use parser::{BlockMap, CLOSE, Cut, LINK_CLOSE, PAD, ParsedDoc, Source, SpanMap, parse_doc_with, unpadded_cow};
#[cfg(test)]
use parser::unpadded;
#[cfg(test)]
use parser::parse_doc;
use render::{Renderer, hash_of, rendered_keys, source_copy};
#[cfg(test)]
use render::test_renderer;
#[cfg(test)]
use stream::parse_streaming_with;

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
    List { start: Option<u64>, items: Vec<Vec<Block>> },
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
    Image { src: String, alt: String, title: String },
}

/// A GFM table. Rows may have fewer cells than there are columns.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Table {
    /// One per column: `:--` and none are `Start`, `:-:` is `Center`, `--:` is `End`.
    pub align: Vec<Align>,
    pub head: Vec<Inline>,
    pub rows: Vec<Vec<Inline>>,
    /// The source ends inside the last row (or the header), so it may still grow.
    pub open: bool,
}

/// Markdown source as an element. See the module docs for cost and keys.
pub struct Markdown {
    src: MarkdownSource,
    key: Option<String>,
    stream_key: Option<StreamSourceKey>,
    style: Option<MarkdownStyle>,
    block_keys: Vec<(usize, String)>,
    highlights: Vec<(Vec<Range<usize>>, Highlight)>,
    dialect: Dialect,
    input_transform: Option<InputTransform>,
    reveal: f32,
    reveal_unit: rune::RevealUnit,
    reveal_caret: Option<rune::Live<[f32; 4]>>,
    streaming: bool,
    streaming_motion: bool,
    on_link: Option<LinkWire>,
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
    copy_source: bool,
    scroll_wide: bool,
    wrap_code: bool,
    wrap_anywhere: bool,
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
    link_favicon: Option<link_icon::FaviconWire>,
    link_pill: Option<links::LinkPillWire>,
    emoji: Option<emoji::EmojiWire>,
    images: Option<image::ImageWire>,
    on_image: Option<image::ImagePress>,
    missing_image: MissingImage,
    trailing_last_line: Option<(f32, El)>,
    justify: bool,
    reveal_lines: Option<f32>,
}

#[cfg(test)]
thread_local! {
    static RENDERS: Cell<usize> = const { Cell::new(0) };
}

macro_rules! markdown_setters {
    () => {};
    ($(#[$m:meta])* [set] $f:ident($p:ident: $T:ty) => $field:ident; $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$field = $p; self }
        markdown_setters!($($rest)*);
    };
    ($(#[$m:meta])* [some] $f:ident($p:ident: $T:ty) => $field:ident; $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$field = Some($p); self }
        markdown_setters!($($rest)*);
    };
    ($(#[$m:meta])* [flag] $f:ident() => $field:ident; $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self) -> Self { self.$field = true; self }
        markdown_setters!($($rest)*);
    };
    ($(#[$m:meta])* [rc] $f:ident($p:ident: $T:ty) => $field:ident; $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$field = Some(Rc::new($p)); self }
        markdown_setters!($($rest)*);
    };
    ($(#[$m:meta])* [hash_key] $f:ident($p:ident: impl Hash) => $field:ident; $($rest:tt)*) => {
        $(#[$m])* pub fn $f(mut self, $p: impl Hash) -> Self { self.$field = Some(crate::syntax::hash_of($p)); self }
        markdown_setters!($($rest)*);
    };
}

impl Markdown {
    pub fn new(src: impl Into<String>) -> Markdown {
        Markdown { src: MarkdownSource::Owned(src.into()), key: None, stream_key: None, style: None, block_keys: Vec::new(), highlights: Vec::new(), dialect: Dialect::default(), input_transform: None, reveal: -1.0, reveal_unit: rune::RevealUnit::Word, reveal_caret: None, streaming: false, streaming_motion: true, on_link: None, on_link_secondary: None, on_link_hover: None, link_keys: links::LinkMemoKeys::default(), link_menu: true, link_look: None, link_help: None, link_ring: None, link_targets: None, code_link: None, text_links: None, inline_text: None, inline_text_key: None,
            on_task: None, tasks_read_only: false, selectable: false, copy_source: false, scroll_wide: false, wrap_code: false, wrap_anywhere: false, tentative: None, highlighter: Highlighter::builtin(),
            renderers: None,
            diagram_frame: None,
            diagram_frame_key: None,
            code_frame: None, code_frame_key: None, diff_frame: None, code_wrap: None, code_wrap_key: None, quote_frame: None, link_favicon: None, link_pill: None, emoji: None, images: None, on_image: None, missing_image: MissingImage::Glyph, trailing_last_line: None, justify: false, reveal_lines: None }
    }
    /// Highlight UTF-8 byte ranges of the Markdown source string (see [`find`]).
    ///
    /// Ranges refer to the source passed to [`Markdown::new`] (as `pulldown_cmark`'s offset
    /// iterator reports them) and map across inline formatting, code blocks, headings, lists,
    /// blockquotes and tables without reshaping text or shifting layout. Each highlight is
    /// reachable by [`Tx::scroll_into_view`](rune::Tx::scroll_into_view) and
    /// [`Cx::layout`](rune::Cx::layout) under its [`Highlight::key`], or under
    /// [`Markdown::highlight_key`]`(i)` when no key was set on it.
    /// Backgrounds, rings and foreground colours are paint-only. Matches add no layout nodes;
    /// [`Runtime::elements`](rune::Runtime::elements) reports a `mark` per rendered fragment.
    /// Empty/out-of-source ranges paint nothing; partial UTF-8 characters expand to boundaries.
    ///
    /// ```
    /// # use rune_kit_core::{Case, Kit, Markdown, markdown};
    /// # let (src, query) = ("Hello **world**", "world");
    /// # let kit = Kit::neutral(true);
    /// let view = Markdown::new(src).highlights(markdown::find(src, query, Case::Insensitive)).build(&kit);
    /// ```
    pub fn highlights(mut self, highlights: impl IntoIterator<Item = impl HighlightItem>) -> Self {
        self.highlights = highlights.into_iter().map(HighlightItem::into_ranges).collect();
        self
    }
    /// Stable element and document key for this Markdown view (also applied as the returned
    /// root element's [`El::key`]). Pass an explicit key (or [`StreamSourceKey`] /
    /// [`Self::block_keys`]) when a streaming justified document should preserve its greedy tail
    /// breaks across `streaming(true) -> streaming(false)`.
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }
    /// Default key (`"md-mark-{index}"`) for the `index`-th highlight in [`Self::highlights`]
    /// when [`Highlight::key`] was not set on it.
    pub fn highlight_key(index: usize) -> String { format!("md-mark-{index}") }
    /// Stable keys as `(source_byte_offset, key)` pairs. The offset is the start of the first
    /// source line of a rendered top-level block (including any indentation), not its ordinal.
    /// Recompute offsets against the current source after edits; keep the IDs themselves stable.
    /// Unmatched offsets are ignored: differing parser boundaries cannot shift later IDs.
    /// Missing, empty or duplicate IDs fall back to an unused `b{index}`. For duplicate offsets,
    /// the first pair wins. Nested blocks keep index keys beneath their top-level parent's key.
    /// Retained blocks spring to new positions and sizes; additions enter and removals stay
    /// mounted during their exit transition.
    pub fn block_keys<I, K>(mut self, keys: I) -> Self
    where
        I: IntoIterator<Item = (usize, K)>,
        K: Into<String>,
    {
        self.block_keys = keys.into_iter().map(|(at, key)| (at, key.into())).collect();
        self
    }
    /// Shows the first `lines` lines of the document's last paragraph (a fraction fades in part
    /// of the next), so a paragraph that arrives whole reveals line by line in place.
    pub fn reveal_lines(mut self, lines: Option<f32>) -> Self {
        self.reveal_lines = lines.filter(|l| l.is_finite()).map(|l| l.max(0.0));
        self
    }
    /// Called when a GFM task list item (`- [ ]`, `- [~]` or `- [x]`) is clicked, or pressed with
    /// Space while focused: `(state, block_key, marker_offset, checked)`. Enter does not toggle.
    /// `block_key` is the top-level block's key ([`Self::block_keys`], or `b{index}`),
    /// `marker_offset` is the byte offset of `[` in the source's `[ ]`/`[~]`/`[x]` marker,
    /// including nested items, and `checked` is the new state (an in-progress `[~]` checks). The offset refers to the source used to
    /// build this view, so the caller can replace `source[offset + 1..offset + 2]`.
    /// Without a handler, or with [`Self::tasks_read_only`], task checkboxes
    /// are read-only. Shares its slot with [`Self::on_task_tx`] (the later call wins).
    pub fn on_task<S: 'static>(self, f: impl Fn(&mut S, &str, usize, bool) + 'static) -> Self {
        self.on_task_tx(move |s: &mut S, key, item, checked, _| f(s, key, item, checked))
    }
    /// [`Self::on_task`] with the [`Tx`] of the press. Replaces any earlier `on_task` or
    /// `on_task_tx` handler (the later call wins).
    pub fn on_task_tx<S: 'static>(mut self, f: impl Fn(&mut S, &str, usize, bool, &mut Tx) + 'static) -> Self {
        let f = Rc::new(f);
        self.on_task = Some(Rc::new(move |e: El, key: Rc<str>, item: usize, checked: bool| {
            let f = f.clone();
            e.on_press(move |s: &mut S, tx: &mut Tx| f(s, &key, item, checked, tx))
        }));
        self
    }
    markdown_setters! {
        /// Replaces the kit-derived style in [`Self::build`].
        [some] style(style: MarkdownStyle) => style;
        /// Justify paragraphs and list items total-fit ([`El::justify_total_fit`]), keeping inline
        /// code and links whole. Headings, code, tables and quotes with code stay ragged.
        /// While [`Self::streaming`] is on without [`Self::reveal_lines`], the still-open trailing
        /// paragraph uses greedy justified breaks ([`El::justify`] with [`El::wrap_greedy`]) so
        /// earlier closed lines never reflow on append, upgrading to total-fit once closed.
        [set] justify(on: bool) => justify;
        /// The source is still arriving: a table's last row, with no newline after it yet, is left
        /// out of the column widths until it ends, and a diagram brings in each node and edge as
        /// its line arrives. The tail draws as what it's about to become: an emphasis, strike or
        /// code span still open draws styled (never its markers), markers at the very end wait for
        /// the next character, and a trailing `| …` line waits until it's a table or isn't. Off,
        /// the text is whole. Pair with [`Self::streaming_motion`]`(false)` to keep this structural
        /// streaming behaviour without visual motion or transitions.
        [set] streaming(on: bool) => streaming;
        /// Keeps GFM task list checkboxes read-only (unfocusable and unpressable), even when an
        /// [`Self::on_task`] or [`Self::on_task_tx`] handler was set.
        [flag] tasks_read_only() => tasks_read_only;
        /// Lets people select and copy the text (see [`El::selectable`]) as one selection across
        /// paragraphs, headings, list items, quotes, code blocks and table cells
        /// ([`El::selection_group`]): Cmd+A selects the whole block, and Cmd+C copies the text as
        /// drawn, laid out as plain text: a blank line around paragraphs, headings, quotes and code
        /// blocks, list items on their own lines after `- `, `1. ` or `- [ ] ` (a nested list indented
        /// past its parent's marker), and a tab between table cells, without code fences or quote marks (or the
        /// source, with [`Self::copy_source`]). Links still open on a click.
        /// The highlight is [`MarkdownStyle::selection`].
        [set] selectable(on: bool) => selectable;
        /// With [`Self::selectable`], copying a selection copies the Markdown source instead of the
        /// text as drawn ([`El::selection_copy`]), by whole top-level blocks: each block the
        /// selection touches, from its first line to the next block, without trailing blank
        /// lines, and the whole source verbatim when it touches every block (Cmd+A, Cmd+C). A
        /// selection inside one block that leaves part of it out (a word, a line, one list item)
        /// still copies the text as drawn.
        [set] copy_source(on: bool) => copy_source;
        /// The direction the document reads in until its first strong character arrives (and a block
        /// with none in it, before any block has one): a reply's, the direction of the prompt it
        /// answers. Each block then reads the way its own words do, a block with none the way the
        /// block before it does. Code and diffs read left to right always. Without it that's the
        /// direction around the document.
        [some] dir_tentative(dir: rune::Direction) => tentative;
        /// Code blocks keep their lines whole and tables their columns' natural widths, each
        /// scrolling sideways in its own [`El::scroll_x`] viewport when wider than the text column,
        /// with soft left and right edges on code. Off (the default), code wraps and columns shrink.
        [set] scroll_wide(on: bool) => scroll_wide;
        /// Breaks overly long unbroken tokens (URLs, hashes, file paths) inside a word when the
        /// token alone would overflow its line (CSS `overflow-wrap: anywhere`), while normal words
        /// still break at spaces (`false` by default). Applies to paragraphs, headings, lists,
        /// block quotes, table cells, diff fences, and code fences when [`Self::scroll_wide`] is off.
        ///
        /// ```
        /// # use rune_kit_core::{Kit, Markdown};
        /// # let src = "";
        /// # let kit = Kit::neutral(true);
        /// let view = Markdown::new(src).wrap_anywhere(true).build(&kit);
        /// ```
        [set] wrap_anywhere(on: bool) => wrap_anywhere;
        /// Draws `f(card, frame)` in place of each diagram's card, so an app can put its own
        /// controls on it (a button that opens it larger) or key it. Fences that draw as their
        /// source, or nothing yet while streaming, don't come here.
        ///
        /// ```
        /// # use rune::{El, col};
        /// # use rune_kit_core::Markdown;
        /// # fn open_button(_: &str) -> El { col() }
        /// # let src = "";
        /// # let _ =
        /// Markdown::new(src).diagram_frame(|card, d| col().key(format!("diagram-{}", d.index)).child(card).child(open_button(d.source)))
        /// # ;
        /// ```
        [rc] diagram_frame(f: impl Fn(El, &DiagramFrame<'_>) -> El + 'static) => diagram_frame;
        /// Cache key for [`Self::diagram_frame`]: pass everything the frame closure captures beyond
        /// `DiagramFrame` itself (palette, lightbox hidden id, etc.) so settled diagrams stay memoised
        /// across streaming tokens and rebuild only when the key changes.
        [hash_key] diagram_frame_key(key: impl Hash) => diagram_frame_key;
        /// Draws `f(card, frame)` in place of each code block's card, so an app can put its own
        /// controls on it (a Copy button). Diagrams that draw as their source and diff fences don't
        /// come here (see [`Self::diff_frame`]).
        ///
        /// ```
        /// # use rune::{El, col};
        /// # use rune_kit_core::Markdown;
        /// # fn copy_button(_: &str) -> El { col() }
        /// # let src = "";
        /// # let _ =
        /// Markdown::new(src).code_frame(|card, c| col().key(format!("code-{}", c.index)).child(card).child(copy_button(c.source)))
        /// # ;
        /// ```
        [rc] code_frame(f: impl Fn(El, &CodeFrame<'_>) -> El + 'static) => code_frame;
        /// Cache key for [`Self::code_frame`]: pass everything the frame closure captures beyond
        /// `CodeFrame` itself (palette, active copy ticks, wrap default, device scale) so settled code
        /// blocks stay memoised across streaming tokens and rebuild only when the key changes.
        [hash_key] code_frame_key(key: impl Hash) => code_frame_key;
        /// Cache key for [`Self::code_wrap`]: pass a digest of any per-block wrap overrides so settled
        /// code blocks stay memoised while no override changes.
        [hash_key] code_wrap_key(key: impl Hash) => code_wrap_key;
        /// Draws `f(card, frame)` in place of each ```` ```diff ```` (or `patch`) fence's card, so an
        /// app can put its own controls on it (a Copy patch button) or add a header. Ordinary code
        /// fences still go to [`Self::code_frame`].
        ///
        /// ```
        /// # use rune::{El, col};
        /// # use rune_kit_core::Markdown;
        /// # fn copy_button(_: &str) -> El { col() }
        /// # let src = "";
        /// # let _ =
        /// Markdown::new(src).diff_frame(|card, d| col().key(format!("diff-{}", d.index)).child(copy_button(d.source)).child(card))
        /// # ;
        /// ```
        [rc] diff_frame(f: impl Fn(El, &DiffFrame<'_>) -> El + 'static) => diff_frame;
        /// Wraps long lines in code blocks (`white-space: pre-wrap; overflow-wrap: anywhere`,
        /// overriding [`Self::scroll_wide`] for code blocks) instead of scrolling them sideways
        /// (`false` by default). Wrapped blocks keep per-line shaping (`El::by_line`), syntax
        /// highlighting, Find highlights, screen-reader line runs, and a stable text `NodeId` path
        /// across toggles so reveal does not replay and active selection stays intact.
        [set] wrap_code(wrap: bool) => wrap_code;
        /// Per-block override for code-block wrapping: called with `(block_index, source)` (where
        /// `block_index` counts both code and Mermaid blocks, matching [`CodeFrame::index`]) and
        /// returns whether that block wraps long lines (overriding [`Self::wrap_code`]).
        [rc] code_wrap(f: impl Fn(usize, &str) -> bool + 'static) => code_wrap;
        /// Draws `f(quote, frame)` in place of each block quote, so an app can put its own controls
        /// on it (a button that copies the whole quote). Quotes inside a quote come here too.
        ///
        /// ```
        /// # use rune::{El, col};
        /// # use rune_kit_core::Markdown;
        /// # fn copy_button(_: &str) -> El { col() }
        /// # let src = "";
        /// # let _ =
        /// Markdown::new(src).quote_frame(|quote, q| col().child(quote).child(copy_button(q.text)))
        /// # ;
        /// ```
        [rc] quote_frame(f: impl Fn(El, &QuoteFrame<'_>) -> El + 'static) => quote_frame;
        /// Colours code blocks with `h` (by default [`Highlighter::builtin`]).
        [set] highlighter(h: Highlighter) => highlighter;
    }
    /// Colours code blocks with `f` instead of the built-in highlighter: it gets a fence's language
    /// as written (its info string's first word; `None` for an indented block or a bare fence)
    /// and the code, and returns byte ranges of the code with a token kind, which the style's
    /// [`SyntaxTheme`] colours, or a colour of its own. See [`Highlighter`] for caching, and
    /// [`Highlighter::builtin`] to fall back on for other languages.
    ///
    /// ```
    /// # use rune_kit_core::{Markdown, syntax::{Highlight, Highlighter}};
    /// # fn my_cobol(_: &str) -> Vec<Highlight> { Vec::new() }
    /// # let src = "";
    /// # let _ =
    /// Markdown::new(src).highlight(|lang, code| match lang {
    ///     Some("cobol") => my_cobol(code),
    ///     _ => Highlighter::builtin().highlight(lang, code).to_vec(),
    /// })
    /// # ;
    /// ```
    pub fn highlight(self, f: impl Fn(Option<&str>, &str) -> Vec<crate::syntax::Highlight> + 'static) -> Self {
        self.highlighter(Highlighter::new(f))
    }
    /// Places `child` (such as a chat timestamp or read receipt) at the trailing edge of the
    /// document's last paragraph line when it fits with at least `gap` points between them, or on
    /// a trailing-aligned row below when it does not fit, when the last line is right-to-left, or
    /// when the document is empty or ends with a non-paragraph block (code block, table, list,
    /// block quote, heading, image, or horizontal rule).
    ///
    /// Measured in the single layout pass with zero extra text shaping, so row height is exact on
    /// frame 1.
    ///
    /// ```
    /// # use rune::{TextStyle, text};
    /// # use rune_kit_core::{Kit, Markdown};
    /// # let kit = Kit::neutral(true);
    /// let meta = TextStyle::new(11.0, 400.0).lh(14.0);
    /// let _view = Markdown::new("See you at **noon**!")
    ///     .trailing_on_last_line(8.0, text("12:34").font(meta))
    ///     .build(&kit);
    /// ```
    pub fn trailing_on_last_line(mut self, gap: f32, child: El) -> Self {
        let gap = if gap.is_finite() { gap.max(0.0) } else { 0.0 };
        self.trailing_last_line = Some((gap, child));
        self
    }

    pub fn build(mut self, k: &Kit) -> El {
        let style = self.style.take().unwrap_or_else(|| MarkdownStyle::from_kit(k));
        self.render(&style)
    }

    /// Builds with `style`, for apps without a [`Kit`] (see [`MarkdownStyle::neutral`]).
    pub fn render(self, style: &MarkdownStyle) -> El { self.render_inner(style, None) }

    pub(super) fn render_inner(mut self, style: &MarkdownStyle, borrowed_src: Option<&str>) -> El {
        let reveal_caret = self.reveal_caret.take();
        let root_key = self.key.take();
        let src_ref = borrowed_src.unwrap_or_else(|| self.src.as_str());
        let has_fence = src_ref.contains("```") || src_ref.contains("~~~");
        let may_have_math = renderers::may_have_math(src_ref);
        let global_renderers_active = renderers::has_any_global_renderer();
        let doc_id = render::greedy_doc_id(
            root_key.as_deref(),
            self.stream_key,
            &self.block_keys,
            self.dialect,
            self.input_transform.as_ref(),
        );
        let can_cache = !self.streaming && self.stream_key.is_none()
            && self.on_link.is_none() && self.on_link_secondary.is_none() && self.on_link_hover.is_none()
            && self.link_look.is_none() && self.link_help.is_none() && self.link_ring.is_none()
            && self.link_targets.is_none() && self.code_link.is_none() && self.input_transform.is_none()
            && self.text_links.is_none() && self.inline_text.is_none() && self.on_task.is_none() && !(self.selectable && self.copy_source)
            && self.highlighter.is_builtin() && self.renderers.is_none() && self.diagram_frame.is_none()
            && self.code_frame.is_none() && self.diff_frame.is_none()
            && self.code_wrap.is_none() && self.quote_frame.is_none() && self.link_favicon.is_none() && self.link_pill.is_none()
            && self.emoji.is_none() && self.images.is_none() && self.on_image.is_none()
            && self.trailing_last_line.is_none()
            && !(cfg!(feature = "mermaid") && src_ref.contains("mermaid"))
            && !(cfg!(feature = "math") && may_have_math)
            && !(global_renderers_active && (has_fence || may_have_math));
        let settled_greedy_tail = !self.streaming
            && self.justify
            && self.reveal_lines.is_none()
            && render::has_streamed_greedy_doc(doc_id);
        let root = if can_cache {
            let renderer_gen = if has_fence || may_have_math { renderers::renderer_generation() } else { 0 };
            let h = rune::memo::digest(&(
                (
                    src_ref, style, root_key.as_deref(), &self.block_keys, &self.highlights,
                    self.reveal.to_bits(), self.reveal_unit, self.dialect, renderer_gen,
                ),
                (
                    [
                        self.streaming_motion, self.tasks_read_only, self.link_menu, self.selectable,
                        self.scroll_wide, self.wrap_code, self.wrap_anywhere, self.justify,
                        settled_greedy_tail,
                    ],
                    if settled_greedy_tail { doc_id } else { None },
                    self.reveal_lines.map(f32::to_bits), self.missing_image, self.tentative,
                ),
            ));
            rune::memo::cached(h, || self.render_uncached(style, borrowed_src, doc_id, settled_greedy_tail))
        } else {
            self.render_uncached(style, borrowed_src, doc_id, settled_greedy_tail)
        };
        let root = if let Some(k) = root_key { root.key(k) } else { root };
        if let Some(live) = reveal_caret { root.reveal_caret_into(&live) } else { root }
    }

    fn render_uncached(mut self, style: &MarkdownStyle, borrowed_src: Option<&str>, doc_id: Option<u64>, settled_greedy_tail: bool) -> El {
        #[cfg(test)]
        RENDERS.with(|n| n.set(n.get() + 1));
        let src_ref = borrowed_src.unwrap_or_else(|| self.src.as_str());
        let transform = self.input_transform.as_ref();
        let need_copy_backing = self.selectable && self.copy_source && borrowed_src.is_some();
        let ((blocks, sources, tasks, starts, maps), orig_meta, orig_chunks, copy_snap) = match (self.streaming, self.stream_key) {
            (true, Some(key)) => {
                let (doc, meta, chunks, snap) = stream_cached_verified(src_ref, key, self.dialect, transform, need_copy_backing);
                (doc, meta, Some(chunks), snap)
            }
            (false, Some(key)) => {
                let (doc, meta, snap) = doc_cached_verified(src_ref, key, self.dialect, transform, need_copy_backing);
                (doc, meta, None, snap)
            }
            (true, None) => {
                let (doc, meta, chunks) = stream_cached_with_transform(src_ref, self.dialect, transform);
                (doc, meta, Some(chunks), None)
            }
            (false, None) => {
                let (doc, meta) = doc_cached_with_transform(src_ref, self.dialect, transform);
                (doc, meta, None, None)
            }
        };
        let (blocks, maps, meta) = match &self.text_links {
            Some(wire) => text_links::apply(&blocks, &maps, &orig_meta, wire),
            None => (blocks, maps, orig_meta.clone()),
        };
        let chunks = orig_chunks.filter(|_| Rc::ptr_eq(&meta, &orig_meta) && meta.len() == blocks.len());
        let keys = if self.block_keys.is_empty() {
            Vec::new()
        } else {
            let mut by_start = std::collections::HashMap::with_capacity(self.block_keys.len());
            for (offset, key) in &self.block_keys {
                by_start.entry(*offset).or_insert(key.as_str());
            }
            starts.iter().map(|at| by_start.get(at).map_or_else(String::new, |&k| k.to_owned())).collect()
        };
        let dirs = bidi::Dirs::default();
        let root_dir = chunks.as_deref().map_or_else(|| meta.iter().find_map(|p| p.dir), |c| c.root_dir(&meta)).or(self.tentative);
        let code_frame = (self.code_frame.is_some() || self.code_wrap.is_some() || self.wrap_code).then(|| CodeWire {
            frame: self.code_frame.clone(), frame_key: self.code_frame_key,
            wrap: self.code_wrap.clone(), wrap_key: self.code_wrap_key, wrap_default: self.wrap_code,
        });
        if blocks.is_empty() && (self.streaming || settled_greedy_tail) {
            render::clear_streamed_greedy_doc(doc_id);
        }
        let r = Renderer {
            trailing_last_line: RefCell::new(self.trailing_last_line.take()),
            cfg: &self, src: src_ref, s: style, sources,
            next_source: Cell::new(0), next_diff: Cell::new(0),
            tasks, next_task: Cell::new(0),
            current_block_key: RefCell::new("b0".into()), current_top_block: Cell::new(0),
            doc_id, code_frame, flow: Cell::default(), settled_greedy_tail,
        };
        let chunked = self.streaming && keys.is_empty() && blocks.len() > render::LEAF_SIZE && chunks.is_some();
        // The document reads the way its first words do; until any arrive, the way it was asked.
        let root = memo::with_renderer(&r, || {
            bidi::directed(r.blocks_with_chunks(&blocks, Some(&meta), chunks.as_deref(), &maps, &keys, true, &dirs), root_dir).selection_group(self.selectable)
        });
        let root = if self.streaming && !self.streaming_motion { root.instant_changes() } else { root };
        if !(self.selectable && self.copy_source) { return root; }
        let names = if chunked { Vec::new() } else { rendered_keys(blocks.len(), &keys) };
        let copy_src = match (borrowed_src, copy_snap) {
            (_, Some(snap)) => CopySourceOwner::Epoch(snap),
            (None, None) => CopySourceOwner::Source(self.src),
            (Some(s), None) => CopySourceOwner::Owned(copy_src_string(s)),
        };
        root.selection_copy(move |sel| copy_src.with_str(|s| source_copy(s, &starts, &names, chunked, sel)))
    }
}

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
mod perf_tests;
#[cfg(test)]
mod renderers_tests;
#[cfg(test)]
mod streaming_chunk_tests;
#[cfg(test)]
mod streaming_motion_tests;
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
mod wrap_diff_tests;
