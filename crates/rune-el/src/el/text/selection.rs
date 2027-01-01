//! Selection and copy builders. Link, field and copy-exclusion builders live in submodules.

use super::*;

mod a11y;
mod field;
mod links;

impl El {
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
            if t.redacted || t.has_text_path() || record_input_selectable(&mut self.cold, on, true) { return self; }
            if on {
                crate::el::used::mark_clipboard();
                crate::el::used::mark_selection();
            }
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
    /// Marks this text selectable only when `SELECTION_HOOK` is already registered, so internal
    /// fallback UI (such as panic recovery) never statically roots `runtime::selection` into
    /// apps that do not otherwise use text selection.
    #[doc(hidden)] pub fn set_selectable_if_hooked(&mut self) {
        if !crate::el::used::selection_used() {
            return;
        }
        if let Some(t) = &mut self.text {
            if t.redacted || t.has_text_path() || record_input_selectable(&mut self.cold, true, false) {
                return;
            }
            t.selectable = true;
            if self.handlers.cursor.is_none() {
                t.flags
                    .set(crate::el::text_spec::TextFlags::SELECTABLE_CURSOR, true);
            }
        }
    }
    /// Makes the [`El::selectable`] texts inside this element one selection, in tree order, as
    /// the paragraphs of a web page are: a drag from one into another selects across them (the
    /// gaps between included), Shift-click extends into any of them, Cmd+A selects them all and
    /// Cmd+C copies their text joined by a newline (or the blank line [`El::copy_breaks`] asks
    /// for, after any [`El::copy_prefix`]), or a tab between texts side by side (table cells). Double- and triple-clicks still take a word or paragraph of one text. Text that
    /// isn't selectable (a list marker) is skipped. Outside a group each text is its own.
    pub fn selection_group(mut self, on: bool) -> Self {
        if on {
            crate::el::used::mark_selection();
        }
        self.flags.set(ElFlags::SELECTION_GROUP, on);
        self
    }
    /// Opts an [`El::selectable`] text element or [`El::selection_group`] container into keyboard
    /// caret browsing, as in Chrome's caret browsing mode: the element becomes focusable via click
    /// or Tab, draws a 1.5 pt caret when focused and collapsed under keyboard focus modality
    /// (matching `:focus-visible`, or on pointer focus too via [`El::caret_on_pointer_focus`];
    /// coloured by [`El::caret`], else [`El::color`] / [`Cx::foreground`](crate::Cx::foreground)),
    /// moves by character, word, visual line, page, and line or document `Home`/`End`, extends the
    /// selection with `Shift` across mounted sibling texts and unmounted `virtual_rows` /
    /// `virtualize` rows in tree order (keeping offscreen anchors pinned for copy), collapses a
    /// non-empty selection on plain `Left`/`Right`, scrolls enclosing viewports to keep the caret
    /// in view, preserves `Cmd/Ctrl+C` and `Cmd/Ctrl+A`, and always keeps logical selection,
    /// arrow-key navigation, and accessibility `TextPattern` endpoints active. Off by default,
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
        if on {
            crate::el::used::mark_selection();
        }
        if on || self.cold.get().is_some() {
            self.cold_mut().focus.caret_browsing = on;
        }
        self
    }
    /// Show the collapsed [`El::caret_browsing`] caret on pointer focus too, rather than only
    /// under keyboard focus modality (matching `:focus-visible`). Parallels
    /// [`El::focus_ring_always`].
    ///
    /// ```
    /// use rune::{El, text};
    ///
    /// let _doc: El = text("Always show caret on click")
    ///     .selectable(true)
    ///     .caret_browsing(true)
    ///     .caret_on_pointer_focus();
    /// ```
    pub fn caret_on_pointer_focus(mut self) -> Self {
        self.cold_mut().focus.caret_on_pointer_focus = true;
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
        crate::el::used::mark_selection();
        self.handlers.selection_copy = Some(Rc::new(f));
        self
    }
    /// The HTML copying puts on the clipboard beside the copied plain text, for the same
    /// selection: a document drawn from source copies its tables, lists and headings as rich text
    /// for a word processor or a spreadsheet.
    ///
    /// Works on its own or paired with [`El::selection_copy`] on the same element. When
    /// `selection_copy` is unset, the clipboard gets the drawn plain text
    /// ([`TextSelection::text`](crate::TextSelection::text)) beside `f`'s HTML; when
    /// `selection_copy` is also set on this element, `f` runs only when `selection_copy` returns
    /// `Some`. Returning `None` copies plain text alone without HTML. When `selection_copy_html`
    /// is unset, the clipboard gets the HTML of the text as drawn. The nearest ancestor around
    /// both ends of the selection carrying either hook answers.
    ///
    /// ```
    /// # use rune::col;
    /// # let _ =
    /// col().selection_group(true)
    ///     .selection_copy_html(|sel| Some(format!("<p>{}</p>", sel.text())))
    /// # ;
    /// ```
    pub fn selection_copy_html(mut self, f: impl Fn(&crate::TextSelection) -> Option<String> + 'static) -> Self {
        crate::el::used::mark_selection();
        self.handlers.selection_copy_html = Some(Rc::new(f));
        self
    }
    /// Chooses the [`DragImage`](crate::DragImage) shown under the pointer when a text selection
    /// inside this element is dragged out of the window to another app (without disabling
    /// selection dragging the way [`El::drag_out`] does).
    ///
    /// May be attached to an [`El::selectable`] text element, a [`text_input`](crate::text_input)
    /// field, or an enclosing container such as an [`El::selection_group`]. The nearest element
    /// covering both ends of the selection answers. `f` runs once when the pointer crosses the
    /// drag threshold on a host that supports OS drag-out, receiving read-only app state `&S` and
    /// the [`TextSelection`](crate::TextSelection) (as [`Tx::text_selection`] reports it, or a
    /// single-entry selection for a `text_input`).
    ///
    /// Returning `Some(image)` attaches it with [`DragItem::image`](crate::DragItem::image) when
    /// the drag hands off to the OS. Returning `None` keeps the default snapshot of the pressed
    /// element unchanged. Never runs for [`El::secure`] or [`El::redacted`] text.
    ///
    /// ```
    /// # use rune::{DragImage, col};
    /// # struct App { badge: Option<DragImage> }
    /// # let _ =
    /// col().selection_group(true)
    ///     .selection_drag_image(|s: &App, _sel| s.badge.clone())
    /// # ;
    /// ```
    #[inline]
    pub fn selection_drag_image<S: 'static>(
        self,
        f: impl Fn(&S, &crate::TextSelection) -> Option<crate::DragImage> + 'static,
    ) -> Self {
        use crate::el::handlers::zst_cache::CachedHandler;
        self.selection_drag_image_inner(
            <SelectionDragImageFn as CachedHandler>::get_or_init::<SelectionDragImageTag, S, _>(
                f,
                |f| -> SelectionDragImageFn {
                    Rc::new(move |s, sel| f(crate::states::downcast_ref::<S>(s), sel))
                },
            ),
        )
    }
    /// [`El::selection_drag_image`] delivering read-only state via
    /// [`StateRef`](crate::states::StateRef) so non-generic component builders can supply a
    /// selection drag image without naming the app's state type `S`.
    #[inline]
    pub fn selection_drag_image_handler(
        self,
        f: impl Fn(crate::states::StateRef<'_>, &crate::TextSelection) -> Option<crate::DragImage> + 'static,
    ) -> Self {
        use crate::el::handlers::zst_cache::CachedHandler;
        self.selection_drag_image_inner(
            <SelectionDragImageFn as CachedHandler>::get_or_init::<SelectionDragImageHandlerTag, (), _>(
                f,
                |f| -> SelectionDragImageFn {
                    Rc::new(move |s, sel| f(crate::states::StateRef::new(s), sel))
                },
            ),
        )
    }
    /// [`El::selection_drag_image`] for a component that does not read the app's state.
    #[inline]
    pub fn selection_drag_image_any(
        self,
        f: impl Fn(&crate::TextSelection) -> Option<crate::DragImage> + 'static,
    ) -> Self {
        use crate::el::handlers::zst_cache::CachedHandler;
        self.selection_drag_image_inner(
            <SelectionDragImageFn as CachedHandler>::get_or_init::<SelectionDragImageAnyTag, (), _>(
                f,
                |f| -> SelectionDragImageFn { Rc::new(move |_, sel| f(sel)) },
            ),
        )
    }
    #[inline(never)]
    fn selection_drag_image_inner(mut self, handler: SelectionDragImageFn) -> Self {
        crate::el::used::mark_selection();
        self.handlers.selection_drag_image = Some(handler);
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
        crate::el::used::mark_selection();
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
        if self.cold.virtual_selection_skip_eager != skip {
            self.cold_mut().virtual_selection_skip_eager = skip;
        }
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
        crate::el::used::mark_selection();
        self.handlers.on_selection_change = Some(Rc::new(move |s, change, tx| f(downcast::<S>(s), change, tx)));
        self
    }
    /// Draws and lays out, but the pointer and keyboard pass through this element and
    /// everything inside it, as with HTML's `inert`: a press, hover, scroll, drop or tooltip
    /// goes to whatever is under it (an ancestor or an element drawn below), along with that
    /// element's cursor. Handlers inside never run from input, nothing inside takes focus (Tab
    /// skips it, a field asking for focus doesn't get it, and focus already inside drops), and
    /// the subtree is omitted from the accessibility tree on native and web. `on_layout` and
    /// `Cx::layout` still see its rects. For a
    /// document drawn under an editor that takes its presses itself.
    pub fn inert(mut self) -> Self {
        self.flags.set(ElFlags::INERT, true);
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
        let next = [before, after];
        if self.text.as_deref().is_some_and(|t| t.cold.copy_breaks != next)
            && let Some(t) = &mut self.text
        {
            t.cold.copy_breaks = next;
        }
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
    /// Whether pressing inside an existing non-empty selection and dragging past the drag
    /// threshold starts a text drag to move or copy text within a text field, into another
    /// editable text field, or out to another application. Works on both
    /// [`text_input`](crate::text_input) fields and read-only [`El::selectable`] text (including
    /// [`positioned_text`](crate::positioned_text)).
    ///
    /// On by default (`true`); pass `false` on a selectable text element so pressing inside its
    /// selection starts a new selection (and keeps the I-beam cursor) without turning off
    /// `App::text_drag_and_drop` for text fields in the same window. Secure text never drags, and
    /// read-only text only copies/drags out.
    #[inline]
    pub fn drag_selection(mut self, on: bool) -> Self {
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            i.drag_selection = on;
        } else if let Some(t) = &mut self.text {
            if !on {
                t.cold.no_drag_selection = true;
            } else if let Some(cold) = t.cold.get_mut_if_some() {
                cold.no_drag_selection = false;
            }
        }
        self
    }
    /// The selection highlight of [`El::selectable`] text or a text field, drawn alike for both.
    pub fn selection_color(mut self, color: Color) -> Self {
        if let Some(i) = self.cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) {
            i.selection = color;
            i.selection_inked = true;
        }
        if self.text.as_deref().is_some_and(|t| t.cold.selection != color)
            && let Some(t) = &mut self.text
        {
            t.cold.selection = color;
        }
        self
    }
}

struct SelectionDragImageTag;
struct SelectionDragImageHandlerTag;
struct SelectionDragImageAnyTag;

/// Pins a fallible edit-access closure to the signature [`El::on_edit_opt`] and
/// [`EditLens::new_opt`] need, so Rust ties the returned borrow to the state:
/// `.on_edit_opt(edit_access_opt(move |s: &mut App| s.rows.get_mut(i)))`.
pub fn edit_access_opt<S, F: for<'a> Fn(&'a mut S) -> Option<&'a mut TextEdit>>(f: F) -> F {
    crate::el::used::mark_edit();
    f
}

/// Records [`El::selectable`] on a [`text_input`](crate::text_input)'s [`InputSpec`] without
/// setting `TextSpec::selectable` until flatten demotes an eligible read-only field.
fn record_input_selectable(cold: &mut ElColdSlot, on: bool, register: bool) -> bool {
    let Some(inp) = cold.get_mut_if_some().and_then(|c| c.input.as_deref_mut()) else {
        return false;
    };
    if on && register {
        crate::el::used::mark_clipboard();
        crate::el::used::mark_selection();
    }
    inp.selectable = on;
    true
}
