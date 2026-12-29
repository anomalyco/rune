//! Constructors, configuration setters, and virtual-closure snapshot helpers on [`Markdown`].

use super::*;

#[derive(Clone)]
pub(super) struct VisibleBlocksWire {
    pub(super) handler: rune::VisibleRowsHandler,
    pub(super) type_id: std::any::TypeId,
    pub(super) captures: bool,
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
        Markdown {
            src: MarkdownSource::Owned(src.into()),
            key: None,
            stream_key: None,
            style: None,
            block_keys: Vec::new(),
            highlights: highlight::Highlights::new(),
            dialect: Dialect::default(),
            input_transform: None,
            reveal: -1.0,
            reveal_unit: rune::RevealUnit::Word,
            reveal_caret: None,
            streaming: false,
            streaming_motion: true,
            stable_block_paths: false,
            windowed: false,
            on_visible_blocks: None,
            on_visible_blocks_key: None,
            on_link: None,
            on_link_call: None,
            on_highlight: None,
            on_link_secondary: None,
            on_link_hover: None,
            link_keys: links::LinkMemoKeys::default(),
            link_menu: true,
            link_look: None,
            link_help: None,
            link_ring: None,
            link_targets: None,
            code_link: None,
            text_links: None,
            inline_text: None,
            inline_text_key: None,
            on_task: None,
            tasks_read_only: false,
            selectable: false,
            drag_selection: true,
            word_at: None,
            copy_source: false,
            copy_source_with: None,
            copy_html: true,
            mono_tab_columns: rune::text::DEFAULT_MONO_TAB_COLUMNS,
            scroll_wide: false,
            wrap_code: false,
            wrap_anywhere: false,
            word_break: rune::WordBreak::Normal,
            tentative: None,
            highlighter: Highlighter::builtin(),
            renderers: None,
            diagram_frame: None,
            diagram_frame_key: None,
            code_frame: None,
            code_frame_key: None,
            diff_frame: None,
            code_wrap: None,
            code_wrap_key: None,
            quote_frame: None,
            alert_title: None,
            alert_title_key: None,
            details: None,
            table_frame: None,
            table_header_cell: None,
            table_frame_key: None,
            table_collapsed: None,
            table_column_hidden: None,
            table_state_key: None,
            link_favicon: None,
            link_mark: None,
            link_pill: None,
            emoji: None,
            images: None,
            on_image: None,
            missing_image: MissingImage::Glyph,
            trailing_last_line: None,
            justify: false,
            reveal_lines: None,
            heading_level_offset: 0,
            preserve_list_numbers: false,
        }
    }

    /// Overrides what counts as a word when double-clicking or word-dragging in selectable
    /// Markdown text (forwarded to [`El::word_at`](rune::El::word_at)). Returning `None` falls
    /// back to Rune's built-in Unicode word boundary rule.
    pub fn word_at<F>(mut self, f: F) -> Self
    where
        F: Fn(&str, usize) -> Option<Range<usize>> + 'static,
    {
        let type_id = std::any::TypeId::of::<F>();
        let captures = std::mem::size_of::<F>() != 0;
        let f = Rc::new(f);
        self.word_at = Some(LinkWire {
            wire: Rc::new(move |e: El| {
                let f = f.clone();
                e.word_at(move |s, at| f(s, at))
            }),
            type_id,
            captures,
        });
        self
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
    pub fn highlight_key(index: usize) -> String {
        format!("md-mark-{index}")
    }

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

    /// Enables folding HTML `<details>`/`<summary>` blocks with open state held by the app.
    ///
    /// - `open(index, open_attr)` returns whether the `index`th `<details>` block in document
    ///   order shows its body; `open_attr` is `true` when the tag carries an `open` attribute.
    /// - `toggle(state, index, open, tx)` runs when the summary is pressed (or activated with
    ///   Enter/Space while focused) to request the new `open` state.
    ///
    /// Also enables [`Dialect::details`](super::Dialect::details). To parse `<details>` as
    /// always-open, non-pressable sections without a handler, set `Dialect::new().details(true)`.
    /// While [`Self::streaming`] is `true`, an unclosed `<details>` stays visible.
    pub fn details<S: 'static>(
        mut self,
        open: impl Fn(usize, bool) -> bool + 'static,
        toggle: impl Fn(&mut S, usize, bool, &mut Tx) + 'static,
    ) -> Self {
        let toggle = Rc::new(toggle);
        self.dialect.details = true;
        self.details = Some(DetailsWire {
            open: Rc::new(open),
            toggle: Rc::new(move |e: El, index: usize, next_open: bool| {
                let toggle = Rc::clone(&toggle);
                e.on_press(move |s: &mut S, tx: &mut Tx| toggle(s, index, next_open, tx))
            }),
        });
        self
    }

    /// Called with the index range `start..end` of top-level blocks currently overlapping the
    /// enclosing vertical scroll viewport: on initial layout, and whenever that visible range
    /// changes (unchanged ranges are suppressed, matching `El::on_visible_rows`).
    ///
    /// Works for both windowed ([`Self::windowed`]`(true)`) and eager documents: when eager (or at
    /// `<= 32` blocks), every block stays mounted while the reported range reflects only the
    /// blocks intersecting the scroll viewport. Delivery timing and return-value semantics match
    /// [`El::on_visible_rows`](rune::El::on_visible_rows): return `true` when `f` changed state
    /// the view reads (so the view runs again in that frame), or `false` when it only updated
    /// bookkeeping (so scrolling skips extra view builds). Unused documents pay no overhead.
    ///
    /// Non-capturing handlers stay memoised automatically; pass [`Self::on_visible_blocks_key`]
    /// when a capturing handler should stay memoised across unchanged renders.
    ///
    /// ```
    /// # use std::ops::Range;
    /// # use rune_kit_core::{Kit, Markdown};
    /// # #[derive(Default)] struct App { visible: Range<usize> }
    /// # let kit = Kit::neutral(true);
    /// let _view = Markdown::new("# Title\n\nParagraph")
    ///     .on_visible_blocks(|s: &mut App, range| {
    ///         s.visible = range;
    ///         false
    ///     })
    ///     .build(&kit);
    /// ```
    pub fn on_visible_blocks<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Range<usize>) -> bool + 'static,
    ) -> Self {
        let (type_id, captures) = links::fn_meta(&f);
        self.on_visible_blocks = Some(VisibleBlocksWire {
            handler: rune::VisibleRowsHandler::new(f),
            type_id,
            captures,
        });
        self
    }

    /// Cache key for [`Self::on_visible_blocks`]: pass everything a capturing handler depends on
    /// so unchanged documents stay memoised and rebuild only when the key changes. Non-capturing
    /// handlers stay memoised automatically without a key.
    pub fn on_visible_blocks_key(mut self, key: impl Hash) -> Self {
        self.on_visible_blocks_key = Some(crate::syntax::hash_of(key));
        self
    }

    markdown_setters! {
        /// Replaces the kit-derived style in [`Self::build`].
        [some] style(style: MarkdownStyle) => style;
        /// Shifts the accessibility heading level (ARIA `aria-level`, clamped to `1..=6`) of every
        /// Markdown heading by `offset` (`0` by default) without changing visual font size, colour,
        /// or margins.
        [set] heading_level_offset(offset: u8) => heading_level_offset;
        /// Keeps each ordered list item's written number (for example `1.`, `3.`, `5.`) instead of
        /// renumbering sequentially from the list's first item as CommonMark specifies (`false` by
        /// default).
        [set] preserve_list_numbers(on: bool) => preserve_list_numbers;
        /// Justify paragraphs and list items total-fit ([`El::justify_total_fit`]), keeping inline
        /// code and links whole. Headings, code, tables and quotes with code stay ragged.
        /// While [`Self::streaming`] is on without [`Self::reveal_lines`], the still-open trailing
        /// paragraph uses greedy justified breaks ([`El::justify`] with [`El::wrap_greedy`]) so
        /// earlier closed lines never reflow on append, upgrading to total-fit once closed.
        [set] justify(on: bool) => justify;
        /// The source is still arriving. A table sizes its columns to the first body row as it
        /// arrives and to later rows at their newline. A diagram brings in each node and edge as
        /// its line arrives. The tail draws as what it's about to become: an emphasis, strike or
        /// code span still open draws styled (never its markers), markers at the very end wait for
        /// the next character, and a trailing `| …` line waits until it's a table or isn't. Off,
        /// the text is whole. Pair with [`Self::streaming_motion`]`(false)` to keep this structural
        /// streaming behaviour without visual motion or transitions, and pair with
        /// [`Self::windowed`]`(true)` when streaming long documents inside a vertical scroll viewport
        /// so only visible blocks plus overscan stay mounted.
        [set] streaming(on: bool) => streaming;
        /// Keep top-level block paths stable as the document grows and settles. Enable for the
        /// entire lifetime of a streamed document containing interactive blocks. Uses the same
        /// two grouping levels from the first block through the last. Caller-supplied block keys
        /// and windowed documents keep their own paths.
        [set] stable_block_paths(on: bool) => stable_block_paths;
        /// Windows large GFM tables (`> 32` body rows) and long top-level block sequences (`> 32`
        /// blocks) inside an enclosing vertical scroll viewport via [`El::virtual_rows_erased`] so
        /// only visible blocks/rows plus overscan are built and laid out (`false` by default).
        /// Keeps table headers mounted above virtualized bodies, preserves independent horizontal
        /// table scrolling and full-document selection/copy across unmounted blocks and table rows,
        /// and appends streaming blocks/rows in `O(1)` without clearing measured heights.
        [set] windowed(on: bool) => windowed;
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
        /// With [`Self::selectable`], whether pressing inside an existing non-empty selection and
        /// dragging starts a built-in text drag (forwarded to [`El::drag_selection`]). On by
        /// default (`true`); pass `false` so pressing inside a selection starts a new selection
        /// (keeping the I-beam cursor) without turning off `App::text_drag_and_drop` for text
        /// fields in the same window.
        [set] drag_selection(on: bool) => drag_selection;
        /// With [`Self::selectable`], copying a selection copies the Markdown source instead of the
        /// text as drawn ([`El::selection_copy`]), by whole top-level blocks: each block the
        /// selection touches, from its first line to the next block, without trailing blank
        /// lines, and the whole source verbatim when it touches every block (Cmd+A, Cmd+C). A
        /// selection inside one block that leaves part of it out (a word, a line, one list item)
        /// still copies the text as drawn.
        [set] copy_source(on: bool) => copy_source;
        /// With [`Self::selectable`], lets the app format copied selections using a
        /// [`MarkdownSourceMap`] that maps each [`SelectedText`](rune::SelectedText)'s drawn byte
        /// offsets back to the original Markdown source (including partial selections inside a
        /// block or across blocks, with the exact `block_keys`, dialect, transform, chunked, and
        /// windowed state). Returning `None` falls back to [`Self::copy_source`] (when enabled) or
        /// the drawn text.
        [rc] copy_source_with(f: impl Fn(&rune::TextSelection, &MarkdownSourceMap) -> Option<String> + 'static) => copy_source_with;
        /// With [`Self::selectable`], whether copying also writes a `text/html` clipboard flavor
        /// alongside plain text (`true` by default). Pass `false` for plain-text-only copy.
        [set] copy_html(on: bool) => copy_html;
        /// Width of each monospace tab stop in space columns inside code blocks (defaults to `4`,
        /// [`rune::text::DEFAULT_MONO_TAB_COLUMNS`]).
        [set] mono_tab_columns(columns: std::num::NonZeroU8) => mono_tab_columns;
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
        /// Sets the word-breaking mode for wrapped text (default
        /// [`WordBreak::Normal`](rune::WordBreak::Normal)), forwarded to
        /// [`El::word_break`](rune::El::word_break). Applies to paragraphs, headings, lists,
        /// block quotes, `<details>` summaries, table cells, missing-image alt text, diff fences,
        /// and code fences (including lazily built [`Self::windowed`] blocks).
        [set] word_break(mode: rune::WordBreak) => word_break;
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
        /// Draws `f(card, frame)` in place of each GFM table. When the table is collapsed via
        /// [`Self::table_collapsed`], `card` is an empty full-width column placeholder. Under
        /// [`MarkdownStyle::prose_center`], the returned element keeps the table's centred card
        /// width (or [`MarkdownStyle::prose_width`] when collapsed).
        [rc] table_frame(f: impl Fn(El, &TableFrame<'_>) -> El + 'static) => table_frame;
        /// Wraps each rendered GFM table header cell with `f(cell, info)` so an app can attach
        /// per-column controls (such as a hover hide button). Keyed by [`Self::table_frame_key`].
        [rc] table_header_cell(f: impl Fn(El, &TableHeaderCell<'_>) -> El + 'static) => table_header_cell;
        /// Cache key for [`Self::table_frame`] and [`Self::table_header_cell`].
        [hash_key] table_frame_key(key: impl Hash) => table_frame_key;
        /// Returns whether the table identified by `(block_key, sub_index)` is collapsed.
        [rc] table_collapsed(f: impl Fn(&str, usize) -> bool + 'static) => table_collapsed;
        /// Returns whether column `col` (original 0-based index) of `(block_key, sub_index)` is
        /// hidden. If every column would be hidden, column `0` stays visible.
        [rc] table_column_hidden(f: impl Fn(&str, usize, usize) -> bool + 'static) => table_column_hidden;
        /// Cache key for [`Self::table_collapsed`] and [`Self::table_column_hidden`].
        [hash_key] table_state_key(key: impl Hash) => table_state_key;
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

    /// Draws the title line of each GitHub alert (see [`Self::alerts`]): `f` receives the kit's
    /// default title element and the [`AlertKind`], and its returned element replaces the title
    /// above the alert body while preserving the alert's `note` role and accessible name.
    ///
    /// Without [`Self::alert_title_key`], blocks containing quotes or alerts are rebuilt on each
    /// render so changes to the closure's output are never hidden by memoisation.
    ///
    /// ```
    /// # use rune::{El, el, row};
    /// # use rune_kit_core::{AlertKind, Markdown};
    /// # fn icon_of(_: AlertKind) -> El { el().a11y_hidden() }
    /// # let src = "> [!NOTE]\n> Heads up.";
    /// # let _ =
    /// Markdown::new(src)
    ///     .alerts(true)
    ///     .alert_title(|title, kind| row().gap(8.0).items_center().child(icon_of(kind)).child(title))
    /// # ;
    /// ```
    pub fn alert_title(mut self, f: impl Fn(El, AlertKind) -> El + 'static) -> Self {
        fn wrap<F: Fn(El, AlertKind) -> El + 'static>(f: F) -> AlertTitleWire {
            AlertTitleWire { run: Rc::new(f), type_id: std::any::TypeId::of::<F>() }
        }
        self.alert_title = Some(wrap(f));
        self
    }

    /// Cache key for [`Self::alert_title`]: pass everything the closure depends on so settled
    /// alert blocks, streaming chunks, and whole-document renders stay memoised and rebuild only
    /// when the key or closure type changes.
    pub fn alert_title_key(mut self, key: impl Hash) -> Self {
        self.alert_title_key = Some(crate::syntax::hash_of(key));
        self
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

    /// Clones this builder's rendering configuration for `'static` virtual-row closures without
    /// copying the document source string, block keys, or one-shot root/trailing elements.
    pub(super) fn clone_for_virtual(&self) -> Markdown {
        let Markdown {
            src: _,
            key: _,
            stream_key,
            style: _,
            block_keys: _,
            highlights,
            dialect,
            input_transform,
            reveal,
            reveal_unit,
            reveal_caret: _,
            streaming,
            streaming_motion,
            stable_block_paths,
            windowed,
            on_visible_blocks: _,
            on_visible_blocks_key: _,
            on_link,
            on_link_call,
            on_highlight,
            on_link_secondary,
            on_link_hover,
            link_keys,
            link_menu,
            link_look,
            link_help,
            on_task,
            tasks_read_only,
            link_ring,
            link_targets,
            code_link,
            text_links,
            inline_text,
            inline_text_key,
            selectable,
            drag_selection,
            word_at,
            copy_source,
            copy_source_with,
            copy_html,
            mono_tab_columns,
            scroll_wide,
            wrap_code,
            wrap_anywhere,
            word_break,
            tentative,
            highlighter,
            renderers,
            diagram_frame,
            diagram_frame_key,
            code_frame,
            code_frame_key,
            diff_frame,
            code_wrap,
            code_wrap_key,
            quote_frame,
            alert_title,
            alert_title_key,
            details,
            table_frame,
            table_header_cell,
            table_frame_key,
            table_collapsed,
            table_column_hidden,
            table_state_key,
            link_favicon,
            link_mark,
            link_pill,
            emoji,
            images,
            on_image,
            missing_image,
            trailing_last_line: _,
            justify,
            reveal_lines,
            heading_level_offset,
            preserve_list_numbers,
        } = self;
        Markdown {
            src: MarkdownSource::default(),
            key: None,
            stream_key: *stream_key,
            style: None,
            block_keys: Vec::new(),
            highlights: highlights.clone(),
            dialect: *dialect,
            input_transform: input_transform.clone(),
            reveal: *reveal,
            reveal_unit: *reveal_unit,
            reveal_caret: None,
            streaming: *streaming,
            streaming_motion: *streaming_motion,
            stable_block_paths: *stable_block_paths,
            windowed: *windowed,
            on_visible_blocks: None,
            on_visible_blocks_key: None,
            on_link: on_link.clone(),
            on_link_call: on_link_call.clone(),
            on_highlight: on_highlight.clone(),
            on_link_secondary: on_link_secondary.clone(),
            on_link_hover: on_link_hover.clone(),
            link_keys: *link_keys,
            link_menu: *link_menu,
            link_look: link_look.clone(),
            link_help: link_help.clone(),
            on_task: on_task.clone(),
            tasks_read_only: *tasks_read_only,
            link_ring: link_ring.clone(),
            link_targets: link_targets.clone(),
            code_link: code_link.clone(),
            text_links: text_links.clone(),
            inline_text: inline_text.clone(),
            inline_text_key: *inline_text_key,
            selectable: *selectable,
            drag_selection: *drag_selection,
            word_at: word_at.clone(),
            copy_source: *copy_source,
            copy_source_with: copy_source_with.clone(),
            copy_html: *copy_html,
            mono_tab_columns: *mono_tab_columns,
            scroll_wide: *scroll_wide,
            wrap_code: *wrap_code,
            wrap_anywhere: *wrap_anywhere,
            word_break: *word_break,
            tentative: *tentative,
            highlighter: highlighter.clone(),
            renderers: renderers.clone(),
            diagram_frame: diagram_frame.clone(),
            diagram_frame_key: *diagram_frame_key,
            code_frame: code_frame.clone(),
            code_frame_key: *code_frame_key,
            diff_frame: diff_frame.clone(),
            code_wrap: code_wrap.clone(),
            code_wrap_key: *code_wrap_key,
            quote_frame: quote_frame.clone(),
            alert_title: alert_title.clone(),
            alert_title_key: *alert_title_key,
            details: details.clone(),
            table_frame: table_frame.clone(),
            table_header_cell: table_header_cell.clone(),
            table_frame_key: *table_frame_key,
            table_collapsed: table_collapsed.clone(),
            table_column_hidden: table_column_hidden.clone(),
            table_state_key: *table_state_key,
            link_favicon: link_favicon.clone(),
            link_mark: link_mark.clone(),
            link_pill: link_pill.clone(),
            emoji: emoji.clone(),
            images: images.clone(),
            on_image: on_image.clone(),
            missing_image: *missing_image,
            trailing_last_line: None,
            justify: *justify,
            reveal_lines: *reveal_lines,
            heading_level_offset: *heading_level_offset,
            preserve_list_numbers: *preserve_list_numbers,
        }
    }
}
