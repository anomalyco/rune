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
    pub(in crate::runtime::selection) texts: Vec<SelectedText>,
    pub(in crate::runtime::selection) text: String,
    pub(in crate::runtime::selection) backward: bool,
    pub(in crate::runtime::selection) truncated: bool,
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
    pub(in crate::runtime::selection) path: String,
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
    pub(crate) row_key: Box<str>,
    pub(crate) child_path: Box<str>,
    pub(crate) byte_offset: usize,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<VirtualDocumentEndpoint>() <= 48);

impl VirtualDocumentEndpoint {
    /// Constructs a logical virtual-list endpoint. Use `child_path: ""` when the row root itself
    /// is the selectable text element.
    pub fn new(
        row_index: usize,
        row_key: impl Into<String>,
        child_path: impl Into<String>,
        byte_offset: usize,
    ) -> Self {
        Self {
            row_index,
            row_key: row_key.into().into_boxed_str(),
            child_path: child_path.into().into_boxed_str(),
            byte_offset,
        }
    }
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
    pub(crate) list_path: Box<str>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<VirtualDocumentCopyRange>() <= 128);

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
    endpoints: Box<[SelectedText]>,
    has_middle: bool,
    materialized: OnceCell<Option<Rc<TextSelection>>>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<LazyVirtualSelection>() <= 192);

impl LazyVirtualSelection {
    pub(crate) fn range_only(range: VirtualDocumentCopyRange) -> Self {
        Self {
            range,
            provider: None,
            endpoints: Box::default(),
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
            endpoints: endpoints.into_boxed_slice(),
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
            texts: self.endpoints.to_vec(),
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
                    texts: self.endpoints.to_vec(),
                    text,
                    backward: self.range.backward,
                    truncated,
                }))
            })
            .as_deref()
    }

    fn fallback_text(&self) -> String {
        match &*self.endpoints {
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

/// The commit, the selection's ends and whether a press is making it: what a selection read
/// from them depends on.
type Basis = (u64, Option<String>, usize, usize, Option<String>, bool);

/// Cached snapshot for `Tx::text_selection` and `Tx::virtual_document_selection`.
pub(in crate::runtime) struct Snapshot {
    from: Basis,
    selection: Option<Rc<TextSelection>>,
    virtual_selection: Option<Rc<LazyVirtualSelection>>,
}

/// What an `El::on_selection_change` watcher last heard: either an eager `TextSelection` (plus
/// optional virtual endpoints) or a lazy endpoint snapshot compared purely by logical range.
#[derive(Clone)]
pub(in crate::runtime::selection) enum HeardSelection {
    Full(Rc<TextSelection>, Option<Rc<LazyVirtualSelection>>),
    Lazy(Rc<LazyVirtualSelection>),
}

/// What each `El::on_selection_change` element last heard, by path, and what that was checked
/// against.
#[derive(Default)]
pub(in crate::runtime) struct Heard {
    from: Option<Basis>,
    pub(in crate::runtime::selection) by_path: crate::runtime::HashMap<String, HeardSelection>,
}

impl Heard {
    pub(in crate::runtime) fn rest(&mut self) {
        crate::runtime::rest::shrink_map(&mut self.by_path, 16);
    }
}

impl crate::runtime::selection::caret::TextInputState {
    /// With nothing selected the basis reads ends of 0: nothing that compares it can change its
    /// answer, since any selection made since differs in its path.
    fn same_selection_basis(&self, commits: u64, from: &Basis) -> bool {
        let phase = &self.selectable.phase;
        let sel = phase.selection();
        from.0 == commits
            && from.1.as_deref() == sel.map(|s| s.path.as_str())
            && from.2 == sel.map_or(0, |s| s.anchor)
            && from.3 == sel.map_or(0, |s| s.focus)
            && from.4.as_deref() == sel.and_then(|s| s.far.as_ref()).map(|f| f.path.as_str())
            && from.5 == phase.dragging()
    }

    /// Whether `selection_changes` has a changed basis to scan for `commits`.
    #[inline]
    pub(in crate::runtime) fn selection_basis_changed(&self, commits: u64) -> bool {
        !self
            .sel_heard
            .from
            .as_ref()
            .is_some_and(|f| self.same_selection_basis(commits, f))
    }

    fn selection_basis(&self, commits: u64) -> Basis {
        let phase = &self.selectable.phase;
        let sel = phase.selection();
        (
            commits,
            sel.map(|s| s.path.clone()),
            sel.map_or(0, |s| s.anchor),
            sel.map_or(0, |s| s.focus),
            sel.and_then(|s| s.far.as_ref()).map(|f| f.path.clone()),
            phase.dragging(),
        )
    }

    fn cached_selection_snapshot(
        &self,
        commits: u64,
    ) -> Option<(Option<Rc<TextSelection>>, Option<Rc<LazyVirtualSelection>>)> {
        let cache = self.sel_snapshot.borrow();
        cache
            .as_ref()
            .filter(|s| self.same_selection_basis(commits, &s.from))
            .map(|s| (s.selection.clone(), s.virtual_selection.clone()))
    }

    fn cache_selection_snapshot(
        &self,
        commits: u64,
        selection: Option<Rc<TextSelection>>,
        virtual_selection: Option<Rc<LazyVirtualSelection>>,
    ) {
        let from = self.selection_basis(commits);
        *self.sel_snapshot.borrow_mut() = Some(Snapshot { from, selection, virtual_selection });
    }
}

impl crate::runtime::RuntimeCore {
    /// Cached selection snapshot for a handler's `Tx` and `El::on_selection_change`.
    ///
    /// - When an `El::virtual_document_copy` provider covers the selection, leaves `selection` as
    ///   `None` so handlers never build intermediate rows or materialize the full string unless
    ///   they explicitly call `Tx::text_selection` / `SelectionChange::selection`.
    /// - When the selection spans unmounted rows of a list with
    ///   `El::virtual_selection_skip_eager(true)`, skips building unmounted rows so
    ///   `Tx::text_selection` returns mounted/pinned pieces only (with `truncated()` set when
    ///   unmounted unpinned rows were skipped).
    pub(in crate::runtime) fn selection_state_snapshot(
        &self,
        app: &dyn crate::runtime::ViewDriver,
    ) -> (Option<Rc<TextSelection>>, Option<Rc<LazyVirtualSelection>>) {
        if self.edit.selectable.phase.selection().is_none() {
            return (None, None);
        }
        if let Some(cached) = self.edit.cached_selection_snapshot(self.commit.commits) {
            return cached;
        }
        let virtual_selection = self.lazy_virtual_selection().map(Rc::new);
        let selection = if virtual_selection.as_ref().is_some_and(|v| v.has_provider()) {
            None
        } else if self.selection_skips_eager_collection() {
            self.collect_virtual_selection_mounted_pinned(None).map(Rc::new)
        } else {
            self.selection(app).map(Rc::new)
        };
        self.edit.cache_selection_snapshot(
            self.commit.commits,
            selection.clone(),
            virtual_selection.clone(),
        );
        (selection, virtual_selection)
    }

    /// The `El::on_selection_change` calls owed since the last check: each element whose part
    /// of the selection changed, started or cleared.
    pub(in crate::runtime) fn selection_changes_impl(
        &mut self,
        app: &dyn crate::runtime::ViewDriver,
    ) -> Vec<crate::runtime::Action> {
        if self.edit.sel_heard.from.as_ref().is_some_and(|f| self.edit.same_selection_basis(self.commit.commits, f)) {
            return Vec::new();
        }
        // A release is heard by whoever holds the selection, though it didn't change.
        let released = self.edit.sel_heard.from.as_ref().is_some_and(|f| f.5 && !self.edit.selectable.phase.dragging());
        self.edit.sel_heard.from = Some(self.edit.selection_basis(self.commit.commits));
        if self.edit.sel_heard.by_path.is_empty()
            && !self.tree.nodes.iter().any(|n| n.handlers.get().is_some_and(|h| h.on_selection_change.is_some()))
        {
            return Vec::new();
        }
        let watchers: Vec<usize> = (0..self.tree.nodes.len())
            .filter(|&i| {
                self.tree.nodes[i].handlers.get().is_some_and(|h| h.on_selection_change.is_some())
                    && !self.subtree_exiting(i)
                    && self.selection_allowed(i)
            })
            .collect();
        if watchers.is_empty() && self.edit.sel_heard.by_path.is_empty() {
            return Vec::new();
        }
        let mut selected: Vec<usize> = self.selection_ranges().into_iter().filter_map(|r| (r.1 < r.2).then_some(r.0)).collect();
        if self.has_nonempty_selection()
            && let Some(lp) = self.host_selection_list_path()
            && let Some(ln) = self.selection_live(lp)
            && !selected.contains(&ln)
        {
            selected.push(ln);
        }
        if self.has_nonempty_selection()
            && let Some(h) = self.selection_holder_end()
        {
            for e in [Some(h), self.focus_holder_end(h)].into_iter().flatten() {
                if let super::virtual_selection::EndRef::Offscreen(vi, ti) = e
                    && let Some(ln) = self.selection_live(&self.offscreen_text(vi, ti).list_path)
                    && !selected.contains(&ln)
                {
                    selected.push(ln);
                }
            }
        }
        let inside = |w: usize, j: usize| std::iter::successors(Some(j), |&p| self.tree.nodes[p].parent()).any(|p| p == w);
        if self.edit.sel_heard.by_path.is_empty() && !watchers.iter().any(|&w| selected.iter().any(|&j| inside(w, j))) {
            return Vec::new();
        }
        let skip_eager_text = self.selection_skips_eager_collection();
        let (sel, vsel) = if !selected.is_empty() { self.selection_state_snapshot(app) } else { (None, None) };
        let (mut out, mut heard) = (Vec::new(), crate::runtime::HashMap::default());
        for w in watchers {
            let path = self.tree.nodes[w].path.to_string();
            let now = if !selected.iter().any(|&j| inside(w, j)) {
                None
            } else if skip_eager_text && let Some(v) = vsel.clone() {
                Some(HeardSelection::Lazy(v))
            } else if let Some(s) = sel.clone() {
                Some(HeardSelection::Full(s, vsel.clone()))
            } else {
                vsel.clone().map(HeardSelection::Lazy)
            };
            let before = self.edit.sel_heard.by_path.remove(path.as_str()).or_else(|| {
                let k = self.edit.sel_heard.by_path.keys().find(|k| super::same_keyed_path(k, &path))?.clone();
                self.edit.sel_heard.by_path.remove(&k)
            });
            let same = match (&before, &now) {
                (Some(HeardSelection::Lazy(a)), Some(HeardSelection::Lazy(b))) => {
                    Rc::ptr_eq(a, b) || a.range == b.range
                }
                (Some(HeardSelection::Full(a, _)), Some(HeardSelection::Full(b, _))) => {
                    Rc::ptr_eq(a, b)
                        || (a.text == b.text
                            && a.backward == b.backward
                            && a.truncated == b.truncated
                            && a.texts.len() == b.texts.len()
                            && a.texts.iter().zip(&b.texts).all(|(x, y)| {
                                x.key == y.key
                                    && x.range == y.range
                                    && x.len == y.len
                                    && x.whole == y.whole
                                    && x.text == y.text
                                    && (x.path == y.path || super::same_keyed_path(&x.path, &y.path))
                            }))
                }
                (None, None) => true,
                _ => false,
            };
            if !same || (released && now.is_some()) {
                let (selection, lazy) = match &now {
                    Some(HeardSelection::Full(s, v)) => (Some(s.clone()), v.clone()),
                    Some(HeardSelection::Lazy(v)) => (None, Some(v.clone())),
                    None => (None, None),
                };
                let change = SelectionChange { selection, lazy, was: before.is_some(), dragging: self.edit.selectable.phase.dragging() };
                out.push(crate::runtime::Action::SelectionChange(path.to_string(), change));
            }
            if let Some(now) = now {
                heard.insert(path, now);
            }
        }
        self.edit.sel_heard.by_path = heard;
        out
    }
}
