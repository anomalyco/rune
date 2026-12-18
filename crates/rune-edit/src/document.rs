//! Construct, export, and replace the document owned by a text field.

use super::*;

impl TextEdit {
    /// Construct a [`TextEdit`] taking ownership of `text` with zero reallocation.
    ///
    /// When loading a large non-secure document (`>= 64 KiB`) of known byte length, pre-allocate
    /// with `String::with_capacity(TextEdit::editing_capacity(len))` before reading so the first
    /// edit avoids reallocating. [`Drop`] wipes the full capacity including spare headroom; secure
    /// models ([`Self::secure`]) leave allocation behavior unchanged.
    #[inline]
    pub fn new(text: impl Into<String>) -> TextEdit {
        Self::from_owned(text.into())
    }

    /// Non-generic body of [`Self::new`], so each `text` type only instantiates the thin shell.
    fn from_owned(text: String) -> TextEdit {
        let n = text.len();
        TextEdit {
            text,
            anchor: n,
            focus: n,
            secondary: Vec::new(),
            composition: ime::Composition::Idle,
            focused: false,
            marks: SharedSlice::EMPTY,
            blocks: BlockStore::default(),
            soft_breaks: SharedSlice::EMPTY,
            typing: Typing::Inherited,
            history: history::empty_history(),
            identity: secure::ModelIdentity::default(),
            group: Group::Closed,
            secure: false,
            revealed: false,
            line_mode: LineMode::Default,
            input_budget: None,
            line_home_end: false,
            return_inserts_newline: false,
            rich: false,
            allowed_marks: None,
            allowed_blocks: None,
            edited_tag: EditedTag::default(),
            content_rev: EditRevision::default(),
            column: Column::Free,
            affinity: Affinity::Downstream,
            dir: FieldDir::Natural,
            concealed: Vec::new(),
            replacements: Vec::new(),
            plain_map: PlainMapCache::default(),
            byte_order: false,
            substitutions: TextSubstitutions::NONE,
            text_replacements: None,
            quote_style: None,
            drag_anchor: amend::DragAnchorSlot::default(),
        }
    }

    /// The seven inline mark kinds allowed on a [`TextEdit`] by default (`Bold`, `Italic`,
    /// `Underline`, `Strike`, `Code`, `Link`, and `Pill`), excluding [`Mark::Color`] so pasted
    /// browser or editor ink colours never enter a rich field unless the app opts in.
    pub(crate) const DEFAULT_ALLOWED_MARKS: u16 =
        (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5) | (1 << 6);

    pub(crate) fn effective_allowed_marks(&self) -> u16 {
        self.allowed_marks.unwrap_or(Self::DEFAULT_ALLOWED_MARKS)
    }

    fn from_rich_parts(
        text: String,
        marks: Vec<MarkRange>,
        blocks: Vec<Block>,
        soft_breaks: Vec<u32>,
        allow_color: bool,
    ) -> TextEdit {
        let mut edit = Self::new(text).rich();
        if allow_color {
            edit.allowed_marks = Some(Self::DEFAULT_ALLOWED_MARKS | (1 << Mark::Color(String::new()).kind_order()));
        }
        edit.marks = SharedSlice::from_vec(marks);
        edit.blocks.set_dense(&blocks);
        edit.soft_breaks = SharedSlice::from_vec(soft_breaks);
        edit.sync_invariants();
        edit.snap_off_rules(false);
        edit
    }

    /// Construct a [`TextEdit`] from plain text, inline [`MarkRange`]s, and per-line [`Block`]s.
    /// Caret starts at the end of `text`. Ranges are clamped to char boundaries and canonicalized,
    /// and `blocks` is padded or truncated to match the number of `\n`-separated lines in `text`.
    /// Passing any [`Mark::Color`] in `marks` enables text colours on the returned field.
    pub fn from_parts(text: impl Into<String>, marks: Vec<MarkRange>, blocks: Vec<Block>) -> TextEdit {
        let allow_color = marks.iter().any(|m| matches!(m.mark, Mark::Color(_)));
        Self::from_rich_parts(text.into(), marks, blocks, Vec::new(), allow_color)
    }

    /// Internal constructor for `html::parse_html_with` that keeps parsed [`Mark::Color`] marks
    /// until [`from_html`](Self::from_html), [`from_html_with_color`](Self::from_html_with_color),
    /// [`from_html_with`](Self::from_html_with), or [`paste_html`](Self::paste_html) applies the
    /// target field's allowed-mark mask.
    pub(crate) fn from_parsed_html(
        text: String,
        marks: Vec<MarkRange>,
        blocks: Vec<Block>,
        soft_breaks: Vec<u32>,
    ) -> TextEdit {
        Self::from_rich_parts(text, marks, blocks, soft_breaks, true)
    }

    /// Rich editing: `⌘B` / `⌘I` / `⌘U` toggle marks, `Shift+Return` inserts a soft break and
    /// [`paste_html`](Self::paste_html) keeps formatting. Off by default, so a plain field leaves
    /// those keys to the app and pastes plain text. [`from_html`](Self::from_html) and
    /// [`from_parts`](Self::from_parts) turn it on. The mark and block methods work either way.
    pub fn rich(mut self) -> Self {
        self.rich = true;
        self
    }

    pub fn is_rich(&self) -> bool {
        self.rich
    }

    /// Parse an HTML fragment (`<b>`, `<strong>`, `<i>`, `<em>`, `<u>`, `<s>`, `<del>`, `<strike>`,
    /// `<a href>`, `<code>`, `<pre>`, `<ul>`, `<ol>`, `<li>`, `<blockquote>`, `<h1>`–`<h6>`,
    /// `<hr>`, `<p>`, `<div>`, `<br>`, and inline `style` for `font-weight`, `font-style`,
    /// `text-decoration`) into a
    /// [`TextEdit`].
    /// Unknown tags keep their text and strip the wrapper; `<script>` and `<style>` are dropped.
    /// Text colours (`style="color:..."`, `<font color>`) are stripped by default; use
    /// [`from_html_with_color`](Self::from_html_with_color) to load saved coloured HTML, or
    /// [`from_html_with_images`](Self::from_html_with_images) /
    /// [`from_html_with`](Self::from_html_with) to map `<img>` elements into [`Mark::Pill`]s.
    pub fn from_html(html_str: &str) -> TextEdit {
        Self::from_html_inner(html_str, false, true, None)
    }

    /// Like [`from_html`](Self::from_html), but opts the returned field into [`Mark::Color`]
    /// (as if built with [`allow_color(true)`](Self::allow_color)) and keeps CSS `style="color:..."`
    /// and `<font color>` text colours.
    ///
    /// ```
    /// use rune_edit::TextEdit;
    /// let edit = TextEdit::from_html_with_color(r#"<p><span style="color:#d93025">red</span></p>"#);
    /// assert_eq!(edit.active_color(), Some("#d93025"));
    /// ```
    pub fn from_html_with_color(html_str: &str) -> TextEdit {
        Self::from_html_inner(html_str, true, true, None)
    }

    /// Like [`from_html`](Self::from_html), mapping each `<img src="..." alt="...">` element to a
    /// [`Mark::Pill`] via `import_image`. Returning `None` skips the image.
    ///
    /// ```
    /// use rune_edit::{HtmlPill, TextEdit};
    /// let edit = TextEdit::from_html_with_images(
    ///     r#"<p>See <img src="https://example.com/a.png" alt="chart"></p>"#,
    ///     |_src, alt| Some(HtmlPill::from_alt("img:1", alt)),
    /// );
    /// assert_eq!(edit.text, "See chart");
    /// assert_eq!(edit.pills().count(), 1);
    /// ```
    #[inline]
    pub fn from_html_with_images<F>(html_str: &str, mut import_image: F) -> TextEdit
    where
        F: FnMut(&str, Option<&str>) -> Option<HtmlPill>,
    {
        Self::from_html_inner(html_str, false, true, Some(&mut import_image))
    }

    /// Like [`from_html`](Self::from_html), configured by [`HtmlOptions`] (text colour,
    /// `<span data-pill>` handling, and `<img>` import).
    #[inline]
    pub fn from_html_with<I, E>(html_str: &str, mut options: HtmlOptions<I, E>) -> TextEdit
    where
        I: FnMut(&str, Option<&str>) -> Option<HtmlPill>,
    {
        let keep_data_pills = options.keep_pills.unwrap_or(true);
        let import = options
            .import_image
            .as_mut()
            .map(|f| f as &mut dyn FnMut(&str, Option<&str>) -> Option<HtmlPill>);
        Self::from_html_inner(html_str, options.allow_color, keep_data_pills, import)
    }

    fn from_html_inner(
        html_str: &str,
        allow_color: bool,
        keep_data_pills: bool,
        import_image: Option<&mut dyn FnMut(&str, Option<&str>) -> Option<HtmlPill>>,
    ) -> TextEdit {
        let mut edit = html::parse_html_with(html_str, keep_data_pills, import_image).rich();
        if allow_color {
            edit = edit.allow_color(true);
        } else {
            edit.allowed_marks = None;
            edit.sync_invariants();
        }
        edit
    }

    /// Serialize the entire document's text, inline marks, and paragraph blocks to safe HTML.
    pub fn to_html(&self) -> String {
        self.to_html_inner(None)
    }

    /// Like [`to_html`](Self::to_html), mapping each [`Mark::Pill`] to an `<img>` element via
    /// `export_image(id, label)`. Returning `None` (or an empty/unsafe `src`) falls back to
    /// `<span data-pill="...">`.
    #[inline]
    pub fn to_html_with_images<F>(&self, mut export_image: F) -> String
    where
        F: FnMut(&str, &str) -> Option<HtmlImage>,
    {
        self.to_html_inner(Some(&mut export_image))
    }

    /// Like [`to_html`](Self::to_html), configured by [`HtmlOptions`].
    #[inline]
    pub fn to_html_with<I, E>(&self, mut options: HtmlOptions<I, E>) -> String
    where
        E: FnMut(&str, &str) -> Option<HtmlImage>,
    {
        let export = options
            .export_image
            .as_mut()
            .map(|f| f as &mut dyn FnMut(&str, &str) -> Option<HtmlImage>);
        self.to_html_inner(export)
    }

    fn to_html_inner(
        &self,
        export_image: Option<&mut dyn FnMut(&str, &str) -> Option<HtmlImage>>,
    ) -> String {
        let e = self.synced();
        html::serialize_html_with(&e, 0..e.text.len(), export_image)
    }

    /// `self` with marks, blocks and caret fitted to `text`, which an app may have assigned
    /// directly.
    fn synced(&self) -> TextEdit {
        let mut e = self.clone();
        e.sync_invariants();
        e
    }

    /// Serialize the current selection (`self.range()`) to HTML, or `""` when the selection is empty.
    pub fn selected_html(&self) -> String {
        self.selected_html_inner(None)
    }

    /// Serialize model byte range `range` of `self` to HTML, or `""` when `range` is empty or the
    /// field is secure.
    pub fn selected_html_range(&self, range: std::ops::Range<usize>) -> String {
        if self.secure {
            return String::new();
        }
        let len = self.text.len();
        let a = Self::clamp_char_boundary(&self.text, range.start.min(len));
        let b = Self::clamp_char_boundary(&self.text, range.end.min(len));
        if a >= b {
            return String::new();
        }
        html::serialize_html_with(&self.synced(), a..b, None)
    }

    /// Like [`selected_html`](Self::selected_html), mapping each wholly selected [`Mark::Pill`] to
    /// an `<img>` element via `export_image(id, label)`. Does not invoke `export_image` when the
    /// selection is empty, the field is secure, or a pill is only partially covered by the
    /// selection.
    #[inline]
    pub fn selected_html_with_images<F>(&self, mut export_image: F) -> String
    where
        F: FnMut(&str, &str) -> Option<HtmlImage>,
    {
        self.selected_html_inner(Some(&mut export_image))
    }

    /// Like [`selected_html`](Self::selected_html), configured by [`HtmlOptions`].
    #[inline]
    pub fn selected_html_with<I, E>(&self, mut options: HtmlOptions<I, E>) -> String
    where
        E: FnMut(&str, &str) -> Option<HtmlImage>,
    {
        let export = options
            .export_image
            .as_mut()
            .map(|f| f as &mut dyn FnMut(&str, &str) -> Option<HtmlImage>);
        self.selected_html_inner(export)
    }

    fn selected_html_inner(
        &self,
        export_image: Option<&mut dyn FnMut(&str, &str) -> Option<HtmlImage>>,
    ) -> String {
        let (a, b) = self.range();
        if a == b || self.secure {
            return String::new();
        }
        html::serialize_html_with(&self.synced(), a..b, export_image)
    }

    /// Inline [`MarkRange`]s on `self.text`, sorted by start byte.
    pub fn marks(&self) -> &[MarkRange] {
        self.marks.as_slice()
    }

    /// Paragraph [`Block`] attributes, one per `\n`-delimited line of `self.text`.
    pub fn blocks(&self) -> &[Block] {
        if self.secure {
            return blocks::single_paragraph_slice();
        }
        self.blocks.as_dense_slice(1 + count_newlines(self.text.as_bytes()))
    }

    /// Replace the inline [`MarkRange`]s on `self.text` and canonicalize them.
    pub fn set_marks(&mut self, marks: Vec<MarkRange>) {
        self.marks = SharedSlice::from_vec(marks);
        self.sync_invariants();
    }

    /// Replace the per-line [`Block`] list on `self.text`.
    pub fn set_blocks(&mut self, blocks: Vec<Block>) {
        self.blocks.set_dense(&blocks);
        self.sync_invariants();
    }

    /// Line indices (`> 0`) created by `Shift+Return` (`<br>`) rather than a hard paragraph break.
    pub fn soft_breaks(&self) -> &[u32] {
        self.soft_breaks.as_slice()
    }

    /// `self` with soft breaks before lines `lines` (indices into `\n`-delimited lines, as
    /// [`soft_breaks`](Self::soft_breaks) returns them): each of those lines continues the
    /// paragraph, list item or quote above it, as `Shift+Return` makes, so a draft rebuilt with
    /// [`from_parts`](Self::from_parts) keeps them. Line 0 and lines past the end are dropped.
    ///
    /// ```
    /// # use rune_edit::{Block, TextEdit};
    /// // "one" then "two" on a new line of the same bullet.
    /// # let _ =
    /// TextEdit::from_parts("one\ntwo", vec![], vec![Block::Bullet(0); 2]).with_soft_breaks(vec![1])
    /// # ;
    /// ```
    pub fn with_soft_breaks(mut self, lines: Vec<u32>) -> Self {
        self.set_soft_breaks(lines);
        self
    }

    /// Replace the soft breaks (see [`with_soft_breaks`](Self::with_soft_breaks)). Like
    /// `set_marks` and `set_blocks`, this isn't an undo step.
    pub fn set_soft_breaks(&mut self, lines: Vec<u32>) {
        self.soft_breaks = SharedSlice::from_vec(lines);
        self.sync_invariants();
    }

    #[doc(hidden)]
    pub fn clear_typing_style(&mut self) {
        self.typing = Typing::Inherited;
    }

    /// Replace the whole draft and discard its history, preserving focus, password mode, and the
    /// incoming `String`'s existing capacity (zero-copy ownership transfer; callers loading a large
    /// known-size document can pre-size it with [`Self::editing_capacity`] before reading).
    /// To replace the whole text as a discrete undo step, use [`Self::replace_text_recorded`]; to shape user input in place, use [`Self::amend_text`].
    #[inline]
    pub fn replace_text(&mut self, text: impl Into<String>) {
        self.replace_owned_text(text.into());
    }

    /// Non-generic body of [`Self::replace_text`].
    fn replace_owned_text(&mut self, text: String) {
        wipe(&mut self.text);
        self.text = text;
        self.content_rev.bump();
        self.clear_drag_anchor();
        self.anchor = self.text.len();
        self.focus = self.anchor;
        self.secondary.clear();
        self.marks.clear();
        self.blocks.clear();
        self.soft_breaks.clear();
        self.concealed.clear();
        self.replacements.clear();
        self.forget_display_maps();
        self.typing = Typing::Inherited;
        self.cancel_composition();
        self.edited_tag = EditedTag(false);
        self.history = history::empty_history();
        if self.group.is_open() {
            self.group = self.group_from_here();
        }
    }

    /// Whether `self.text` is non-empty and still holds the value the app last set, with no user
    /// edit since [`TextEdit::new`] or [`Self::replace_text`]. An empty field is never pristine.
    /// Use `replace_text` for app replacements, even with the same value. Direct mutation of
    /// the public `text` string cannot reset this state and does not zeroize its old allocation.
    ///
    /// While a hidden multi-line [`secure`](Self::secure) field is pristine, the first insertion
    /// replaces the entire value with the new text and the first deletion empties it, regardless
    /// of caret or selection.
    pub fn is_pristine(&self) -> bool {
        !self.text.is_empty() && !self.edited_tag.0
    }

    /// Mark the current `self.text` as user-edited (`!self.is_pristine()`).
    pub fn mark_edited(&mut self) {
        self.edited_tag.0 = true;
    }

    #[doc(hidden)]
    pub fn has_history(&self) -> bool { !self.history.undo.is_empty() || !self.history.redo.is_empty() }

    #[doc(hidden)]
    pub fn same_model(&self, other: &TextEdit) -> bool {
        self.identity.same_model(&other.identity)
    }

    #[doc(hidden)]
    pub fn weak_history(&self) -> std::sync::Weak<History> {
        self.identity.weak_anchor()
    }

    #[doc(hidden)]
    pub fn matches_history(&self, weak: &std::sync::Weak<History>) -> bool {
        self.identity.matches_anchor(weak)
    }

    /// Clears the draft and its history after submission, preserving keyboard focus.
    pub fn clear(&mut self) {
        self.replace_text("");
    }
}
