//! What code sees of the [`El::selectable`](crate::El::selectable) text selection: the
//! selection itself ([`TextSelection`], one [`SelectedText`] per text), logical virtual-list
//! selection endpoints ([`VirtualDocumentCopyRange`], [`VirtualDocumentEndpoint`]), and what an
//! [`El::on_selection_change`](crate::El::on_selection_change) element hears
//! ([`SelectionChange`]). The selection's state and behaviour are in `runtime/selection/selectable.rs`.
use std::cell::OnceCell;
use std::ops::Range;
use std::rc::Rc;

/// A selection of [`El::selectable`](crate::El::selectable) text, as
/// [`Tx::text_selection`](crate::Tx::text_selection) reads it and an
/// [`El::selection_copy`](crate::El::selection_copy) element sees it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextSelection {
    pub(super) texts: Vec<SelectedText>,
    pub(super) text: String,
    pub(super) backward: bool,
    pub(super) truncated: bool,
}

impl TextSelection {
    /// The selected texts in tree order (for [`El::selection_copy`](crate::El::selection_copy),
    /// every text it could reach).
    pub fn texts(&self) -> &[SelectedText] { &self.texts }
    /// The selected text as copying takes it without
    /// [`El::selection_copy`](crate::El::selection_copy): as authored (before
    /// [`El::text_case`](crate::El::text_case)), without [`El::uncopied`](crate::El::uncopied)
    /// bytes, with a newline between texts and a tab between texts side by side (table cells).
    pub fn text(&self) -> &str { &self.text }
    /// The selection's focus (where a drag is, or ended) comes before its anchor (where it
    /// began): it was made dragging up or to the left. A toolbar over it can open at the end
    /// the pointer is at.
    pub fn backward(&self) -> bool { self.backward }
    /// Collection across unbuilt virtual rows ([`El::virtual_rows`](crate::El::virtual_rows) or
    /// [`El::virtualize`](crate::El::virtualize)) hit its cap of 10,000 unbuilt rows or 4 MiB of
    /// UTF-8 text, so [`texts`](Self::texts) and [`text`](Self::text) hold only the prefix
    /// collected before stopping. Always `false` when every selected text is mounted or when
    /// supplied by [`El::virtual_document_copy`](crate::El::virtual_document_copy).
    ///
    /// ```
    /// # use rune::col;
    /// # let _ =
    /// col().selection_group(true).selection_copy(|sel| {
    ///     if sel.truncated() {
    ///         return Some(format!("{}\n[selection truncated]", sel.text()));
    ///     }
    ///     None
    /// })
    /// # ;
    /// ```
    pub fn truncated(&self) -> bool { self.truncated }
}

/// One [`El::selectable`](crate::El::selectable) text of a [`TextSelection`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedText {
    pub(super) path: String,
    pub(super) key: Option<String>,
    pub(super) range: Range<usize>,
    pub(super) len: usize,
    pub(super) whole: bool,
    pub(super) text: String,
    /// The selected bytes of the content, as drawn.
    pub(super) content: String,
}

impl SelectedText {
    /// The text element's path ([`ElementInfo::path`](crate::ElementInfo)); for
    /// [`El::selection_copy`](crate::El::selection_copy), relative to the element that asks,
    /// empty for that element itself.
    pub fn path(&self) -> &str { &self.path }
    /// The text element's own key, if it has one.
    pub fn key(&self) -> Option<&str> { self.key.as_deref() }
    /// The selected bytes of the text's content, empty when none are.
    pub fn range(&self) -> Range<usize> { self.range.clone() }
    /// The length in bytes of the text's content.
    pub fn len(&self) -> usize { self.len }
    /// The text has no content.
    pub fn is_empty(&self) -> bool { self.len == 0 }
    /// Some of the text is selected.
    pub fn is_selected(&self) -> bool { !self.range.is_empty() }
    /// All of the text is selected.
    pub fn is_whole(&self) -> bool { self.whole }
    /// The selected part as copying takes it.
    pub fn text(&self) -> &str { &self.text }
    /// The selected part as a [`TextMark`](crate::TextMark), to paint it as selected after the
    /// selection has gone ([`Cx::mark_texts`](crate::Cx::mark_texts)). Only for a selection
    /// whose paths are whole ([`Tx::text_selection`](crate::Tx::text_selection),
    /// [`El::on_selection_change`](crate::El::on_selection_change)).
    pub fn mark(&self) -> crate::TextMark { crate::TextMark::new(self.path.clone(), self.range.clone(), self.content.clone()) }
}

/// One logical endpoint of a text selection inside a virtualized list
/// ([`El::virtual_rows`](crate::El::virtual_rows) or [`El::virtualize`](crate::El::virtualize)),
/// remaining valid even after its row scrolls out of the mounted window.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct VirtualDocumentEndpoint {
    pub(crate) row_index: usize,
    pub(crate) row_key: String,
    pub(crate) child_path: String,
    pub(crate) byte_offset: usize,
}

impl VirtualDocumentEndpoint {
    /// The 0-based index of the virtual row containing this endpoint in the current commit.
    pub fn row_index(&self) -> usize { self.row_index }
    /// The stable key of the virtual row containing this endpoint.
    pub fn row_key(&self) -> &str { &self.row_key }
    /// The selectable text element's path relative to its row root, or empty when the row root
    /// itself is the selectable text element.
    pub fn child_path(&self) -> &str { &self.child_path }
    /// The UTF-8 byte offset within that text element's content.
    pub fn byte_offset(&self) -> usize { self.byte_offset }
}

/// Ordered logical endpoints of a selection inside a virtualized
/// [`El::selection_group`](crate::El::selection_group) container, handed to
/// [`El::virtual_document_copy`](crate::El::virtual_document_copy) and returned by
/// [`Tx::virtual_document_selection`](crate::Tx::virtual_document_selection) without building
/// unmounted intermediate rows or materializing the full selected text.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct VirtualDocumentCopyRange {
    pub(crate) revision: u64,
    pub(crate) start: VirtualDocumentEndpoint,
    pub(crate) end: VirtualDocumentEndpoint,
    pub(crate) backward: bool,
    pub(crate) list_path: String,
}

impl VirtualDocumentCopyRange {
    /// The backing-document revision passed to
    /// [`El::virtual_document_copy`](crate::El::virtual_document_copy), or `0` when no
    /// provider covers the selection.
    pub fn revision(&self) -> u64 { self.revision }
    /// The earlier endpoint in document (tree) order.
    pub fn start(&self) -> &VirtualDocumentEndpoint { &self.start }
    /// The later endpoint in document (tree) order.
    pub fn end(&self) -> &VirtualDocumentEndpoint { &self.end }
    /// The endpoint where the selection began (anchor): [`end`](Self::end) when
    /// [`backward`](Self::backward) is `true`, else [`start`](Self::start).
    pub fn anchor(&self) -> &VirtualDocumentEndpoint {
        if self.backward { &self.end } else { &self.start }
    }
    /// The endpoint where the selection ended (focus): [`start`](Self::start) when
    /// [`backward`](Self::backward) is `true`, else [`end`](Self::end).
    pub fn focus(&self) -> &VirtualDocumentEndpoint {
        if self.backward { &self.start } else { &self.end }
    }
    /// `true` when the selection's focus precedes its anchor in document order (dragged upward
    /// or to the left).
    pub fn backward(&self) -> bool { self.backward }
    /// The virtual list container's path relative to the
    /// [`El::virtual_document_copy`](crate::El::virtual_document_copy) element (empty when set
    /// directly on the virtual list; full tree path when read without a provider).
    pub fn list_path(&self) -> &str { &self.list_path }
}

/// Cached logical endpoints for a virtual-list selection, plus an optional lazy materializer
/// backed by [`El::virtual_document_copy`](crate::El::virtual_document_copy) so
/// [`Tx::text_selection`](crate::Tx::text_selection) and
/// [`SelectionChange::selection`](crate::SelectionChange::selection) never allocate full strings
/// or build intermediate rows until a handler actually asks for them.
pub(crate) struct LazyVirtualSelection {
    pub(crate) range: VirtualDocumentCopyRange,
    provider: Option<crate::el::VirtualDocumentCopy>,
    endpoints: Vec<SelectedText>,
    has_middle: bool,
    materialized: OnceCell<Option<Rc<TextSelection>>>,
}

impl LazyVirtualSelection {
    pub(crate) fn range_only(range: VirtualDocumentCopyRange) -> Self {
        Self {
            range,
            provider: None,
            endpoints: Vec::new(),
            has_middle: false,
            materialized: OnceCell::new(),
        }
    }

    pub(crate) fn with_provider(
        range: VirtualDocumentCopyRange,
        provider: crate::el::VirtualDocumentCopy,
        endpoints: Vec<SelectedText>,
        has_middle: bool,
    ) -> Self {
        Self {
            range,
            provider: Some(provider),
            endpoints,
            has_middle,
            materialized: OnceCell::new(),
        }
    }

    #[inline]
    pub(crate) fn has_provider(&self) -> bool {
        self.provider.is_some()
    }

    /// Invokes the `virtual_document_copy` provider directly, returning `None` when absent or
    /// when the provider declines so callers holding `ViewDriver` can fall back to full
    /// collection.
    pub(crate) fn try_provider_selection(&self) -> Option<TextSelection> {
        let provider = self.provider.as_ref()?;
        let text = (provider.call)(&self.range)?;
        Some(TextSelection {
            texts: self.endpoints.clone(),
            text,
            backward: self.range.backward,
            truncated: false,
        })
    }

    /// Lazily materializes a [`TextSelection`] via the registered `virtual_document_copy`
    /// provider (at most once per snapshot). Returns `None` when this entry carries endpoints only
    /// (in which case `Tx::selection` holds the full selection).
    pub(crate) fn text_selection(&self) -> Option<&TextSelection> {
        let provider = self.provider.as_ref()?;
        self.materialized
            .get_or_init(|| {
                let (text, truncated) = match (provider.call)(&self.range) {
                    Some(text) => (text, false),
                    None => {
                        let fallback = self.fallback_text();
                        if fallback.is_empty() {
                            return None;
                        }
                        (fallback, self.has_middle)
                    }
                };
                Some(Rc::new(TextSelection {
                    texts: self.endpoints.clone(),
                    text,
                    backward: self.range.backward,
                    truncated,
                }))
            })
            .as_deref()
    }

    fn fallback_text(&self) -> String {
        match self.endpoints.as_slice() {
            [] => String::new(),
            [only] => only.text.clone(),
            [first, last, ..] => match (first.text.is_empty(), last.text.is_empty()) {
                (true, true) => String::new(),
                (false, true) => first.text.clone(),
                (true, false) => last.text.clone(),
                (false, false) => format!("{}\n{}", first.text, last.text),
            },
        }
    }
}

impl std::fmt::Debug for LazyVirtualSelection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LazyVirtualSelection")
            .field("range", &self.range)
            .field("has_provider", &self.provider.is_some())
            .field("materialized", &self.materialized.get().is_some())
            .finish()
    }
}

/// What an [`El::on_selection_change`](crate::El::on_selection_change) element hears.
#[derive(Clone, Debug)]
pub struct SelectionChange {
    pub(super) selection: Option<Rc<TextSelection>>,
    pub(super) lazy: Option<Rc<LazyVirtualSelection>>,
    pub(super) was: bool,
    pub(super) dragging: bool,
}

impl SelectionChange {
    #[inline]
    fn has_selection(&self) -> bool {
        self.selection.is_some() || self.lazy.is_some()
    }
    /// The whole selection while any of it is inside the element, `None` otherwise. When the
    /// selection is covered by [`El::virtual_document_copy`](crate::El::virtual_document_copy),
    /// the string is materialized lazily on first read without building intermediate rows.
    pub fn selection(&self) -> Option<&TextSelection> {
        self.selection
            .as_deref()
            .or_else(|| self.lazy.as_ref().and_then(|l| l.text_selection()))
    }
    /// Ordered logical endpoints when both ends of the selection lie inside the same virtualized
    /// list ([`El::virtual_rows`](crate::El::virtual_rows) or
    /// [`El::virtualize`](crate::El::virtualize)), without materializing the selected string or
    /// building intermediate rows.
    pub fn virtual_document_selection(&self) -> Option<&VirtualDocumentCopyRange> {
        self.lazy.as_ref().map(|l| &l.range)
    }
    /// A selection appeared inside the element, where there was none.
    pub fn started(&self) -> bool { !self.was && self.has_selection() }
    /// The selection cleared or left the element.
    pub fn cleared(&self) -> bool { self.was && !self.has_selection() }
    /// A press is still making the selection (a drag, or the press of a double-click). When it
    /// releases, an element holding some of the selection hears it once more with this false,
    /// even though the selection didn't change, so a toolbar can wait for the release to
    /// open. A selection made by code is never dragging.
    pub fn dragging(&self) -> bool { self.dragging }
}

impl PartialEq for SelectionChange {
    fn eq(&self, other: &Self) -> bool {
        self.was == other.was
            && self.dragging == other.dragging
            && self.virtual_document_selection() == other.virtual_document_selection()
            && self.selection() == other.selection()
    }
}

impl Eq for SelectionChange {}
