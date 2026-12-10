//! Links, spellcheck, placeholder and caret, selection and copy, and edit callbacks.

use super::*;

impl El {
    /// Make a byte range of this text pressable (see [`Link`]). Only the range's shaped glyph
    /// boxes take the pointer, which shows a hand over them; the rest of the text stays
    /// transparent to input. Each link is a Tab stop that Enter or Space presses.
    pub fn link(mut self, link: Link) -> Self {
        if let Some(t) = &mut self.text {
            t.cold.links.push(link);
            if !self.cold.focus.opt_out && !self.cold.focus.disabled {
                self.cold_mut().focus.enabled = true;
            }
        }
        self
    }
    /// The pointer's shape over this text's links while the text is [`El::selectable`] (or sets no
    /// cursor of its own): the hand unless this names another, such as [`Cursor::Default`] for a
    /// link that reads as plain text. Selectable text keeps the I-beam for itself, so
    /// [`El::cursor`] can't say this. Text that isn't selectable and sets a cursor shows that over
    /// its links, and a text field's links keep the hand.
    pub fn link_cursor(mut self, cursor: Cursor) -> Self {
        if let Some(t) = &mut self.text {
            t.cold.link_cursor = Some(cursor);
        }
        self
    }
    /// Called with a [`Link`]'s id when it is clicked, or pressed with Enter or Space while
    /// focused. Read [`Tx::link_rect`] inside the handler for the activated link's first drawn
    /// line box `[left, top, width, height]` in window points (for anchoring a popover or preview
    /// card beside the link on both pointer and keyboard activation). A middle click on a link
    /// calls it too, as a browser opens a link in a new tab: [`Tx::button`] is then
    /// [`PointerButton::Middle`](crate::PointerButton::Middle), for a handler whose link only
    /// opens in place to ignore.
    pub fn on_link<S: 'static>(mut self, f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        if let Some(t) = &mut self.text {
            t.cold.on_link = Some(LinkFn(Rc::new(move |s, id, tx| f(downcast::<S>(s), id, tx))));
        }
        self
    }
    /// Called with a [`Link`]'s id and the point (window points) when a secondary press
    /// (right-click, macOS control-click) lands on its glyphs: a menu for that link. It takes
    /// the press, so ancestors' [`El::on_secondary_press`] and the text's Copy menu don't see
    /// it; elsewhere in the text they still do.
    pub fn on_link_secondary<S: 'static>(mut self, f: impl Fn(&mut S, &str, PointerPress, &mut Tx) + 'static) -> Self {
        if let Some(t) = &mut self.text {
            t.cold.on_link_secondary = Some(LinkSecondaryFn(Rc::new(move |s, id, p, tx| f(downcast::<S>(s), id, p, tx))));
        }
        self
    }
    /// Called when the pointer enters, switches between, or leaves this text's [`Link`] spans:
    /// `(Some(id), Some([left, top, width, height]))` in window points for the hovered link's
    /// hit line box on enter or switch, and `(None, None)` when hover ends (pointer leaves the
    /// link or window, link scrolls away under a stationary pointer, an overlying hit cover
    /// occludes it, or the text unmounts, rebuilds, or becomes disabled/inert).
    ///
    /// Moving within the same link does not re-fire. Read [`Tx::pressing`] inside the handler
    /// to tell whether a mouse button is held down (for example while drag-selecting text).
    /// Disabled links and touch gestures never report hover. Windows without an `on_link_hover`
    /// handler pay no pointer-move work.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Link, Runtime, col, text};
    /// # #[derive(Default)] struct S { hovered: Option<(String, [f32; 4])> }
    /// # fn view(_: &S, _: &mut Cx<S>) -> El {
    /// col().size(240.0, 80.0).child(
    ///     text("Open the docs")
    ///         .link(Link::new(9..13, "https://example.com/docs"))
    ///         .on_link_hover(|s: &mut S, url, rect, _| {
    ///             s.hovered = url.zip(rect).map(|(u, r)| (u.to_owned(), r));
    ///         }),
    /// )
    /// # }
    /// # let mut rt = Runtime::new(S::default(), view, (240.0, 80.0), Env::new(true, 1.0));
    /// # rt.frame(0.0);
    /// # let (x, y) = rt.find("https://example.com/docs").unwrap();
    /// # rt.pointer_move(x, y);
    /// # rt.frame(0.0);
    /// # assert_eq!(rt.state.hovered.as_ref().map(|(u, _)| u.as_str()), Some("https://example.com/docs"));
    /// # rt.pointer_leave();
    /// # rt.frame(0.0);
    /// # assert!(rt.state.hovered.is_none());
    /// ```
    pub fn on_link_hover<S: 'static>(
        mut self,
        f: impl Fn(&mut S, Option<&str>, Option<[f32; 4]>, &mut Tx) + 'static,
    ) -> Self {
        if let Some(t) = &mut self.text {
            t.cold.on_link_hover = Some(LinkHoverFn(Rc::new(move |s, id, rect, tx| {
                f(downcast::<S>(s), id, rect, tx)
            })));
        }
        self
    }
    /// Whether right-clicking (or pressing the context-menu key on) an inline [`Link`] span with
    /// a real address opens Rune's default Open Link / Copy Link context menu (`true` by default).
    ///
    /// The default menu appears only for non-redacted `role("link")` spans that carry an explicit
    /// [`Link::href`] or an `id` passing `open_url::check` (`http:`, `https:`, `mailto:`), and
    /// yields to [`El::on_link_secondary`](crate::El::on_link_secondary) and any element or
    /// ancestor [`El::on_secondary_press`](crate::El::on_secondary_press). Pass `false` to opt out
    /// while keeping plain selectable-text Copy.
    ///
    /// ```
    /// use rune::{Link, text};
    ///
    /// let _plain = text("See https://example.com")
    ///     .link(Link::new(4..23, "https://example.com"))
    ///     .link_menu(false);
    /// ```
    pub fn link_menu(mut self, on: bool) -> Self {
        if let Some(t) = &mut self.text {
            t.flags.set(crate::el::text_spec::TextFlags::NO_LINK_MENU, !on);
        }
        self
    }
    /// Mark this text field's misspelled words, as a browser's `spellcheck` does: the platform's
    /// checker (Windows' spell checking API, AppKit's `NSSpellChecker` on macOS, installed system
    /// Hunspell dictionaries on Linux or fetched Hunspell dictionaries on the web when the
    /// default-on `hunspell` feature is enabled) puts a red
    /// marker under each word the caret has left, and the field's menu offers its suggestions and
    /// Learn Spelling. Off by default; a secure field never checks.
    pub fn spellcheck(mut self, on: bool) -> Self {
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            i.spellcheck = on;
        }
        self
    }
    pub fn placeholder(mut self, s: impl Into<String>, c: Color) -> Self {
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            i.placeholder = s.into();
            i.placeholder_color = c;
            i.placeholder_inked = true;
        }
        self
    }
    /// Lay this field's placeholder out in `style` rather than the field's own, as CSS's
    /// `::placeholder` can: a phone's field types at 16 pt (so iOS doesn't zoom to it) while its
    /// hint keeps the design's size.
    pub fn placeholder_font(mut self, style: TextStyle) -> Self {
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            i.placeholder_style = Some(style);
        }
        self
    }
    /// The insertion caret and selection highlight colours for a text field or
    /// [`El::caret_browsing`] selectable text. Without it, the caret follows the text colour
    /// ([`El::color`], else [`Cx::foreground`](crate::Cx::foreground), else white), matching CSS
    /// `caret-color: auto`, and a text field's selection uses that colour at 20%.
    /// Use [`El::caret_color`] or [`El::selection_color`] to set one without changing the other.
    pub fn caret(mut self, caret: Color, selection: Color) -> Self {
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            i.caret = caret;
            i.selection = selection;
            i.caret_inked = true;
            i.selection_inked = true;
        }
        if let Some(t) = &mut self.text {
            t.cold.caret = Some(caret);
            t.cold.selection = selection;
        }
        self
    }
    /// The insertion caret colour for a text field or [`El::caret_browsing`] selectable text,
    /// without changing the selection highlight (matching CSS `caret-color`). Without it (or
    /// [`El::caret`]), the caret follows the text colour ([`El::color`], else
    /// [`Cx::foreground`](crate::Cx::foreground), else white).
    pub fn caret_color(mut self, color: Color) -> Self {
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            i.caret = color;
            i.caret_inked = true;
        }
        if let Some(t) = &mut self.text {
            t.cold.caret = Some(color);
        }
        self
    }
    /// Whether the insertion caret blinks while this text field (or [`El::caret_browsing`]
    /// selectable text) is focused in an active window. On by default, following the system's
    /// blink rate (or 0.5 s on / 0.5 s off where the platform exposes none) and staying solid
    /// while typing, under reduced motion, or after 60 s idle. Pass `false` to keep a steady caret.
    pub fn caret_blink(mut self, on: bool) -> Self {
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            i.caret_blink = on;
        }
        if let Some(t) = &mut self.text {
            t.flags.set(crate::el::text_spec::TextFlags::NO_CARET_BLINK, !on);
        }
        self
    }
    /// Customizes the insertion caret's geometry (width, vertical inset, corner radius) and
    /// optional smooth opacity pulse for a text field or [`El::caret_browsing`] selectable text.
    ///
    /// [`CaretStyle::default()`](crate::CaretStyle::default) preserves Rune's built-in 1.5 pt
    /// sharp blinking caret without allocating extra text state. Non-finite and out-of-range
    /// values are clamped via [`CaretStyle::sanitized`](crate::CaretStyle::sanitized). When
    /// [`CaretStyle::pulse`](crate::CaretStyle::pulse) is `Some`, opacity eases smoothly with a
    /// cosine curve and resets to full opacity on typing or caret movement, staying solid under
    /// reduced motion, when the window is unfocused, when the OS disables caret blinking, when
    /// [`El::caret_blink`]`(false)` is set, or after 60 s idle.
    pub fn caret_style(mut self, style: crate::CaretStyle) -> Self {
        let normalized = style.sanitized();
        let stored = (!normalized.is_default()).then_some(normalized);
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            i.caret_style = stored;
        }
        if self.text.as_ref().is_some_and(|t| {
            stored.is_some() || t.cold.get().is_some_and(|c| c.caret_style.is_some())
        }) && let Some(t) = &mut self.text
        {
            t.cold.caret_style = stored;
        }
        self
    }
    /// Lets people select this read-only text and copy it, as SwiftUI's
    /// `.textSelection(.enabled)`: drag across it, double-click a word, triple-click a paragraph,
    /// shift-click to extend; Cmd+C (Ctrl+C elsewhere) copies and Cmd+A selects all of it while it
    /// holds the selection; a right-click offers Copy on macOS. It shows the I-beam, isn't a Tab
    /// stop, and a press anywhere else clears the selection. Selecting never re-lays out the
    /// text. Set the highlight with [`El::selection_color`].
    ///
    /// Inside a row that handles input, the row keeps it: a click on the text presses the row,
    /// hover and press paint reach it, and its `on_secondary_press` wins over Copy. A drag that
    /// selects text doesn't press. Inside a draggable (`on_drag`, `drag_out`) row, dragging
    /// drags the row, and double- and triple-clicks still select.
    #[inline]
    pub fn selectable(mut self, on: bool) -> Self {
        self.set_selectable(on);
        self
    }
    /// [`El::selectable`] in place.
    pub fn set_selectable(&mut self, on: bool) -> &mut Self {
        if let Some(t) = &mut self.text {
            if self.cold.input.is_some() || t.redacted { return self; }
            t.selectable = on;
            if on && self.handlers.cursor.is_none() {
                // Keep `handlers` unallocated (864 B `Rc<Handlers>`); cursor hit-testing
                // synthesizes `Cursor::Text` from `SELECTABLE_CURSOR` when `handlers.cursor` is `None`.
                t.flags.set(crate::el::text_spec::TextFlags::SELECTABLE_CURSOR, true);
            } else if !on && t.flags.has(crate::el::text_spec::TextFlags::SELECTABLE_CURSOR) {
                t.flags.set(crate::el::text_spec::TextFlags::SELECTABLE_CURSOR, false);
            }
        }
        self
    }
    /// Makes the [`El::selectable`] texts inside this element one selection, in tree order, as
    /// the paragraphs of a web page are: a drag from one into another selects across them (the
    /// gaps between included), Shift-click extends into any of them, Cmd+A selects them all and
    /// Cmd+C copies their text joined by a newline (or the blank line [`El::copy_breaks`] asks
    /// for, after any [`El::copy_prefix`]), or a tab between texts side by side (table cells). Double- and triple-clicks still take a word or paragraph of one text. Text that
    /// isn't selectable (a list marker) is skipped. Outside a group each text is its own.
    pub fn selection_group(mut self, on: bool) -> Self {
        self.flags.set(ElFlags::SELECTION_GROUP, on);
        self
    }
    /// Opts an [`El::selectable`] text element or [`El::selection_group`] container into keyboard
    /// caret browsing, as in Chrome's caret browsing mode: the element becomes focusable via click
    /// or Tab, draws a 1.5 pt caret when focused and collapsed (coloured by [`El::caret`], else
    /// [`El::color`] / [`Cx::foreground`](crate::Cx::foreground)), moves by character, word, visual
    /// line, page, and line or document `Home`/`End`, extends the selection with `Shift` across
    /// mounted sibling texts and unmounted `virtual_rows` / `virtualize` rows in tree order (keeping
    /// offscreen anchors pinned for copy), collapses a non-empty selection on plain `Left`/`Right`,
    /// scrolls enclosing viewports to keep the caret in view, preserves `Cmd/Ctrl+C` and
    /// `Cmd/Ctrl+A`, and publishes the caret and selection to accessibility. Off by default,
    /// leaving ordinary [`El::selectable`] text non-focusable and untouched.
    ///
    /// ```
    /// use rune::{El, col, text};
    ///
    /// let _doc: El = col()
    ///     .selection_group(true)
    ///     .caret_browsing(true)
    ///     .child(text("First paragraph").selectable(true))
    ///     .child(text("Second paragraph").selectable(true));
    /// ```
    pub fn caret_browsing(mut self, on: bool) -> Self {
        if on || self.cold.get().is_some() {
            self.cold_mut().focus.caret_browsing = on;
        }
        self
    }
    /// What copying a text selection inside this element puts on the clipboard (Cmd+C and the
    /// Copy menu) instead of the selected text as drawn, so a document drawn from source can
    /// copy the source. `f` sees every [`El::selectable`] text inside this element that the
    /// selection could reach (those of its selection group), in tree order, each with its
    /// selected range (empty when it isn't selected) and its path relative to this element.
    /// Return `None` to copy the drawn text after all ([`TextSelection::text`]). When a
    /// selection spans unbuilt virtual rows, collection stops at 10,000 unbuilt rows or 4 MiB of
    /// UTF-8 text and sets [`TextSelection::truncated`]. The nearest such element around both ends
    /// of the selection answers. Kit's `Markdown::copy_source` is one.
    ///
    /// ```
    /// # use rune::col;
    /// # let note = String::from("# Note");
    /// # let _ =
    /// col().selection_group(true)
    ///     .selection_copy(move |sel| sel.texts().iter().all(|t| t.is_whole()).then(|| note.clone()))
    /// # ;
    /// ```
    ///
    /// [`TextSelection::text`]: crate::TextSelection::text
    /// [`TextSelection::truncated`]: crate::TextSelection::truncated
    pub fn selection_copy(mut self, f: impl Fn(&crate::TextSelection) -> Option<String> + 'static) -> Self {
        self.handlers.selection_copy = Some(Rc::new(f));
        self
    }
    /// The HTML copying puts on the clipboard beside [`El::selection_copy`]'s text, for the same
    /// selection: a document drawn from source copies its tables, lists and headings as rich text
    /// for a word processor or a spreadsheet. Only read when this element's `selection_copy`
    /// answers; returning `None` copies its text alone. Unset, the clipboard gets the HTML of the
    /// text as drawn beside it, as without this.
    ///
    /// ```
    /// # use rune::col;
    /// # let _ =
    /// col().selection_group(true)
    ///     .selection_copy(|sel| Some(sel.text().to_uppercase()))
    ///     .selection_copy_html(|sel| Some(format!("<p>{}</p>", sel.text().to_uppercase())))
    /// # ;
    /// ```
    pub fn selection_copy_html(mut self, f: impl Fn(&crate::TextSelection) -> Option<String> + 'static) -> Self {
        self.handlers.selection_copy_html = Some(Rc::new(f));
        self
    }
    /// Endpoint-based clipboard copy for a virtualized [`El::selection_group`] container
    /// ([`El::virtual_rows`](crate::El::virtual_rows) or [`El::virtualize`](crate::El::virtualize)):
    /// tracks the logical `(row_index, row_key, child_path, byte_offset)` of both selection
    /// endpoints as rows scroll in and out of the virtual window and invokes `f` with the ordered
    /// [`VirtualDocumentCopyRange`](crate::VirtualDocumentCopyRange) on copy (`Cmd/Ctrl+C`,
    /// context menu Copy, touch Copy, web copy, and Linux primary selection requests) **without**
    /// building unmounted intermediate rows or hitting the 10,000-row / 4 MiB default cap.
    ///
    /// Pass the backing document's `revision`; it is echoed on
    /// [`VirtualDocumentCopyRange::revision`](crate::VirtualDocumentCopyRange::revision) and
    /// hashed into cross-row selection validity and primary-selection identity so a document
    /// rewrite drops stale selections across unmounted rows. Return `Some(text)` to copy `text`
    /// as plain text without HTML serialization, or `None` to fall back to [`El::selection_copy`]
    /// and the drawn text. While active, handler transactions keep [`Tx::text_selection`] lazy
    /// so events that never read it (or read [`Tx::virtual_document_selection`] instead) neither
    /// build intermediate rows nor invoke `f`.
    ///
    /// May be attached directly to the virtual list element or to an ancestor wrapping it (the
    /// nearest such element covering the virtual list answers; an inner mounted
    /// [`El::selection_copy`] covering both endpoints inside a single row still runs first).
    /// Selections with an endpoint outside the virtual list fall back to [`El::selection_copy`]
    /// and drawn text unchanged.
    ///
    /// ```
    /// # use rune::{GrowthSpec, ScrollSpec, col, text};
    /// # use std::rc::Rc;
    /// # struct Doc { rev: u64, lines: Rc<[String]> }
    /// # let doc = Doc { rev: 1, lines: Rc::from([String::from("alpha"), String::from("beta")]) };
    /// # let lines = doc.lines.clone();
    /// # let _ =
    /// col().scroll(ScrollSpec { stick_bottom: false }).child(
    ///     col()
    ///         .key("doc")
    ///         .selection_group(true)
    ///         .growth(GrowthSpec::default())
    ///         .virtual_rows(
    ///             doc.lines.len(),
    ///             20.0,
    ///             |_: &Doc, i| format!("line-{i}").into(),
    ///             |d: &Doc, i| text(d.lines[i].as_str()).selectable(true),
    ///         )
    ///         .virtual_document_copy(doc.rev, move |range| {
    ///             let (s, e) = (range.start(), range.end());
    ///             if s.row_index() == e.row_index() {
    ///                 return lines.get(s.row_index())?.get(s.byte_offset()..e.byte_offset()).map(str::to_owned);
    ///             }
    ///             let mut out = String::new();
    ///             out.push_str(lines.get(s.row_index())?.get(s.byte_offset()..)?);
    ///             for r in (s.row_index() + 1)..e.row_index() {
    ///                 out.push('\n');
    ///                 out.push_str(lines.get(r)?);
    ///             }
    ///             out.push('\n');
    ///             out.push_str(lines.get(e.row_index())?.get(..e.byte_offset())?);
    ///             Some(out)
    ///         }),
    /// )
    /// # ;
    /// ```
    pub fn virtual_document_copy(
        mut self,
        revision: u64,
        f: impl Fn(&crate::VirtualDocumentCopyRange) -> Option<String> + 'static,
    ) -> Self {
        self.handlers.virtual_document_copy = Some(VirtualDocumentCopy {
            revision,
            call: Rc::new(f),
        });
        self
    }
    /// Opts a virtualized list ([`El::virtual_rows`](crate::El::virtual_rows) or
    /// [`El::virtualize`](crate::El::virtualize)) out of eagerly building unmounted rows during
    /// ordinary event / [`Runtime::update`](crate::Runtime::update) transactions and
    /// [`El::on_selection_change`](crate::El::on_selection_change) dispatch.
    ///
    /// Default is `false` (preserving eager [`Tx::text_selection`](crate::Tx::text_selection)
    /// collection across unmounted rows). When set to `true` and a selection spans unmounted rows
    /// of this list without an [`El::virtual_document_copy`](crate::El::virtual_document_copy)
    /// provider:
    /// - [`Tx::text_selection`](crate::Tx::text_selection) returns already-mounted and pinned
    ///   pieces only, with [`TextSelection::truncated`](crate::TextSelection::truncated) set when
    ///   any unmounted, unpinned row was skipped.
    /// - [`El::on_selection_change`](crate::El::on_selection_change) delivers logical endpoints via
    ///   [`SelectionChange::virtual_document_selection`](crate::SelectionChange::virtual_document_selection)
    ///   without collected text ([`SelectionChange::selection`](crate::SelectionChange::selection)
    ///   is `None` while both endpoints lie inside the virtual list), avoiding spurious callbacks
    ///   when scrolling.
    /// - Full reads via [`Runtime::selection`](crate::Runtime::selection), normal copy
    ///   (`Cmd/Ctrl+C`), and incremental copy
    ///   ([`Runtime::begin_selection_copy`](crate::Runtime::begin_selection_copy) /
    ///   [`Runtime::step_selection_copy`](crate::Runtime::step_selection_copy)) still collect
    ///   unmounted rows.
    pub fn virtual_selection_skip_eager(mut self, skip: bool) -> Self {
        self.cold_mut().virtual_selection_skip_eager = skip;
        self
    }
    /// Hears the [`El::selectable`] text selection change inside this element: when one starts
    /// (the first selected character of a drag, a double-click's word, Cmd+A,
    /// [`Tx::select_text`]), changes, leaves this element or clears. [`SelectionChange`] holds
    /// the whole selection while any of it is inside this element, `None` otherwise, and says
    /// whether it [`started`](crate::SelectionChange::started) or
    /// [`cleared`](crate::SelectionChange::cleared) here. It runs at most once a frame, however
    /// many times a drag moved the selection, before that frame's commit, and once more when the
    /// press making it releases ([`dragging`](crate::SelectionChange::dragging)). A press leaving
    /// only a caret isn't heard. Call [`Tx::live_only`] when the view reads nothing that changed.
    ///
    /// ```
    /// # use rune::col;
    /// # struct Notes { whole_note_highlight: bool }
    /// # let _ =
    /// col().selection_group(true).on_selection_change(|s: &mut Notes, change, _| {
    ///     if change.started() { s.whole_note_highlight = false; }
    /// })
    /// # ;
    /// ```
    ///
    /// [`SelectionChange`]: crate::SelectionChange
    pub fn on_selection_change<S: 'static>(mut self, f: impl Fn(&mut S, &crate::SelectionChange, &mut Tx) + 'static) -> Self {
        self.handlers.on_selection_change = Some(Rc::new(move |s, change, tx| f(downcast::<S>(s), change, tx)));
        self
    }
    /// Draws and lays out, but the pointer and keyboard pass through this element and
    /// everything inside it, as with HTML's `inert`: a press, hover, scroll, drop or tooltip
    /// goes to whatever is under it (an ancestor or an element drawn below), along with that
    /// element's cursor. Handlers inside never run from input, nothing inside takes focus (Tab
    /// skips it, a field asking for focus doesn't get it, and focus already inside drops), and
    /// accessibility reports it inert. `on_layout` and `Cx::layout` still see its rects. For a
    /// document drawn under an editor that takes its presses itself.
    pub fn inert(mut self) -> Self {
        self.flags.set(ElFlags::INERT, true);
        self
    }
    /// Bytes of [`El::selectable`] text that draw but aren't copied, such as the spacing
    /// characters Markdown pads inline code with. A double-click's word stops at them.
    pub fn uncopied(mut self, range: std::ops::Range<usize>) -> Self {
        if let Some(t) = &mut self.text && range.start < range.end {
            let at = t.cold.uncopied.partition_point(|r| (r.0 as usize) < range.start);
            t.cold.uncopied.insert(at, (range.start as u32, range.end as u32));
        }
        self
    }
    /// Excludes authored UTF-8 byte `range` of a static [`text`](crate::text()), [`rich`], or
    /// [`positioned_text`](crate::positioned_text) element from assistive technology
    /// (`Role::TextRun` values and spoken text) while keeping its visual layout, selection,
    /// double-click word boundaries, and clipboard copy behavior unchanged.
    ///
    /// Equivalent to `self.a11y_replace(range, "")`. Useful for inline hidden spoilers (drawn
    /// with transparent ink so revealing does not reflow lines) whose element or inline
    /// [`Link`](crate::Link) already provides the accessible label.
    ///
    /// Ignored on [`El::secure`] elements, text fields, and non-text elements. Empty or
    /// out-of-bounds ranges are ignored without allocating.
    pub fn a11y_exclude(self, range: std::ops::Range<usize>) -> Self {
        self.a11y_replace(range, "")
    }
    /// Replaces authored UTF-8 byte `range` of a static [`text`](crate::text()), [`rich`], or
    /// [`positioned_text`](crate::positioned_text) element with `label` for assistive technology
    /// (`Role::TextRun` values and spoken text) while keeping its visual layout, selection,
    /// double-click word boundaries, and clipboard copy behavior unchanged (appending to any
    /// earlier entries; see [`El::a11y_exclude`]).
    ///
    /// An empty `label` excludes `range` without inserting replacement text. When a replaced
    /// range wraps across multiple visual lines or BiDi runs, `label` is emitted once on the
    /// first run intersecting the range and the remaining covered bytes are omitted. Replaced
    /// and excluded ranges take precedence over overlapping `InlineImage::label` replacements
    /// and [`El::uncopied`] marks so inner text never leaks.
    ///
    /// Ranges are widened to UTF-8 character boundaries (`floor_char_boundary` start,
    /// `ceil_char_boundary` end), sorted stably by `(start, end)`, and trimmed on overlap so
    /// every covered byte stays hidden; touching non-empty labels remain distinct. Ignored on
    /// [`El::secure`] elements, text fields, and non-text elements.
    ///
    /// ```
    /// # use rune::{Color, Span, rich};
    /// let _ = rich("See secret now", vec![Span::new(4, 10).color(Color::TRANSPARENT)])
    ///     .selectable(true)
    ///     .a11y_replace(4..10, "Hidden spoiler");
    /// ```
    #[inline]
    pub fn a11y_replace(self, range: std::ops::Range<usize>, label: impl Into<String>) -> Self {
        if self.cold.get().is_some_and(|c| c.input.is_some())
            || range.start >= range.end
            || self.text.as_ref().is_none_or(|t| t.redacted)
        {
            return self;
        }
        self.a11y_replace_inner(range, label.into())
    }

    fn a11y_replace_inner(mut self, range: std::ops::Range<usize>, label: String) -> Self {
        if let Some(t) = &mut self.text {
            let content = t.content_str();
            let len = content.len();
            if range.start >= len {
                return self;
            }
            let s = content.floor_char_boundary(range.start) as u32;
            let e = content.ceil_char_boundary(range.end.min(len)) as u32;
            if s < e {
                let reps = &mut t.cold.a11y_replacements;
                if let Some(prev) = reps.last_mut()
                    && prev.1 == s
                    && prev.2.is_empty()
                    && label.is_empty()
                {
                    prev.1 = e;
                } else {
                    let in_order = reps.last().is_none_or(|prev| prev.1 <= s);
                    reps.push((s, e, label));
                    if !in_order {
                        crate::el::sort_dedup_a11y_replacements(reps);
                    }
                }
            }
        }
        self
    }
    /// How many newlines copying puts between this [`El::selectable`] text and the text copied
    /// before it, and the text after it, when a [`El::selection_group`] selection takes more than
    /// one: the larger of the two texts' asks, one by default. Two leaves a blank line, as a web
    /// page's paragraphs copy. Texts side by side still take a tab.
    ///
    /// ```
    /// # use rune::text;
    /// # let para = "first para";
    /// # let _ =
    /// text(para).selectable(true).copy_breaks(2, 2) // "first para\n\nsecond para"
    /// # ;
    /// ```
    pub fn copy_breaks(mut self, before: u8, after: u8) -> Self {
        if let Some(t) = &mut self.text { t.cold.copy_breaks = [before, after]; }
        self
    }
    /// Text copying puts before this [`El::selectable`] text when a selection takes it from its
    /// start along with other texts or covers its whole copied text, without drawing it: a list
    /// item's `"- "` or `"1. "`, whose drawn marker isn't selectable. A partial copy of this text
    /// alone leaves it out.
    pub fn copy_prefix(mut self, prefix: impl Into<std::rc::Rc<str>>) -> Self {
        if let Some(t) = &mut self.text { t.cold.copy_prefix = Some(prefix.into()); }
        self
    }
    /// A selection as a browser paints `::selection`, in a text field or [`El::selectable`]
    /// text: its highlight and the ink its selected glyphs take, one pair while the window is
    /// active and another while it isn't ([`SelectionStyle::chromium`](crate::SelectionStyle::chromium)
    /// is Chromium's default). It takes over [`El::caret`]'s and [`El::selection_color`]'s
    /// highlight.
    pub fn selection_style(mut self, style: crate::SelectionStyle) -> Self {
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) { i.selection_style = Some(style); }
        if let Some(t) = &mut self.text { t.cold.selection_style = Some(style); }
        self
    }
    /// The selection highlight of [`El::selectable`] text or a text field, drawn alike for both.
    pub fn selection_color(mut self, color: Color) -> Self {
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            i.selection = color;
            i.selection_inked = true;
        }
        if let Some(t) = &mut self.text { t.cold.selection = color; }
        self
    }
    /// Binds the field to a `TextEdit` in app state. `f` may capture (a row index, say); wrap
    /// a closure in [`edit_access`] so its returned borrow is tied to the state.
    pub fn on_edit<S: 'static>(mut self, f: impl for<'a> Fn(&'a mut S) -> &'a mut TextEdit + 'static) -> Self {
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            i.access = Some(Rc::new(edit_fn(move |s| Some(f(downcast::<S>(s))))));
        }
        self
    }
    /// Binds the field to a `TextEdit` that may no longer exist when an event arrives (for example
    /// inside an `Option<Dialog>` closed earlier in the same turn, or a removed `Vec` row).
    /// Returning `None` drops the event and skips focus/selection sync for this field as if it
    /// were disabled, without needing a spare `TextEdit`. Wrap a capturing closure in
    /// [`edit_access_opt`] if Rust needs help tying the returned borrow to the state.
    pub fn on_edit_opt<S: 'static>(
        mut self,
        f: impl for<'a> Fn(&'a mut S) -> Option<&'a mut TextEdit> + 'static,
    ) -> Self {
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            i.access = Some(Rc::new(edit_fn(move |s| f(downcast::<S>(s)))));
        }
        self
    }
    /// Called when Return submits this text field. In a multi-line field (the default),
    /// Shift+Return and Option+Return insert a newline (as does plain Return inside a list, quote
    /// or code block), while plain Return in a paragraph calls `on_submit` — or presses the
    /// [`El::default_button`] when the field has none.
    pub fn on_submit<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            i.submit = Some(Rc::new(move |s, tx| f(downcast::<S>(s), tx)));
        }
        self
    }
    /// Let dependent layout reflow when this input changes; the typed text remains immediate.
    pub fn animate_edit_layout(mut self) -> Self {
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) { i.animate_layout = true; }
        self
    }
}

/// Pins a fallible edit-access closure to the signature [`El::on_edit_opt`] and
/// [`EditLens::new_opt`] need, so Rust ties the returned borrow to the state:
/// `.on_edit_opt(edit_access_opt(move |s: &mut App| s.rows.get_mut(i)))`.
pub fn edit_access_opt<S, F: for<'a> Fn(&'a mut S) -> Option<&'a mut TextEdit>>(f: F) -> F {
    f
}
